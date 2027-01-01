//! Transmisión de pantalla. Se codifica una vez, y otra más liviana si alguien no llega a recibir la
//! primera, y se envía directo a cada persona que mira;
//! si nadie mira, tampoco uno mismo, no se captura ni se codifica nada.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed},
        mpsc::{self as sync_mpsc, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use iroh::{
    EndpointId,
    endpoint::{Connection, ReadExactError, RecvStream, SendStream, VarInt},
};
use tokio::sync::mpsc;
use windows::Win32::{
    Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12},
    Media::{timeBeginPeriod, timeEndPeriod},
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx},
};

use crate::{
    audio::{Sound, StreamSound, gain},
    capture::{Capture, Frame, Source, still_there},
    codec::{Decoder, Encoder, FPS, Packet, Signal},
    gpu::{Converter, Gpu, Mark, SharedId, Size, texture_size},
    group::Scope,
    net::{self, MAX_MEMBERS, Room},
    quality::{Delivery, Link, MIN_BITRATE, MS, Quality, sort},
};

pub const MAX_STREAMS: usize = 5;
const TICK: Duration = Duration::from_nanos(1_000_000_000 / FPS as u64);
/// Ancho y alto máximos de H.264 en la mayoría de las GPU.
const MAX_SIDE: u32 = 4096;
/// El video sale hacia cada uno por separado: lo que se sube, como mucho, entre todos. Si no entra,
/// alguno pasa a la versión liviana.
const UPLOAD: u32 = 80_000_000;
const CLASS_UPLOAD: u32 = 40_000_000;
/// Lo mínimo a cada uno en una clase.
const CLASS_MIN: u32 = 400_000;
/// Cada cuánto, como mucho, se manda un cuadro completo si miran muchos.
const KEY_PAUSE: Duration = Duration::from_secs(2);
/// Una diapositiva quieta se lee bien con muchos menos bits que un juego: vale más el tamaño.
const CLASS_DETAIL: u32 = 4;
/// Alturas a las que se puede achicar la imagen si la conexión no alcanza.
const LEVELS: [u32; 4] = [1440, 1080, 720, 540];
/// Cuadros que pueden esperar al decodificador. Un juego que le quita la GPU un momento no es una
/// conexión lenta: sin este margen, quien transmite bajaba la calidad para todos.
const WAITING: usize = 15;
/// Imágenes que pueden estar a medio hacer en la GPU, o hechas y esperando su turno.
const UNDERWAY: usize = 6;
/// Lo que quien mira espera a la GPU para mostrar una imagen en el mismo turno en que llegó.
const PATIENCE: Duration = Duration::from_millis(12);
/// Texturas entre las que rota un video: además de esas, la que se ve y las que la ventana puede
/// estar leyendo todavía.
pub const REEL: usize = UNDERWAY + 3;
const HEADER: usize = 17;
const MAX_PACKET: usize = 8 * 1024 * 1024;

/// Una transmisión: de quién es, y si es la segunda, la cámara de quien también comparte pantalla.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Feed {
    pub from: EndpointId,
    pub extra: bool,
}

impl From<EndpointId> for Feed {
    /// La principal.
    fn from(from: EndpointId) -> Self {
        Self { from, extra: false }
    }
}

/// Lado de red: a quién le envío mi pantalla y la de quién recibo.
#[derive(Default)]
pub struct Video {
    /// Lleva la segunda transmisión de cada uno.
    extra: bool,
    viewers: Mutex<HashMap<EndpointId, Viewer>>,
    /// De cada versión.
    last_key: Mutex<[Option<Instant>; 2]>,
    watching: Mutex<HashMap<EndpointId, Watched>>,
    /// Simula una conexión lenta.
    #[cfg(test)]
    limit_kbps: AtomicU32,
}

struct Watched {
    sink: mpsc::Sender<Incoming>,
    volume: f32,
}

struct Viewer {
    queue: mpsc::UnboundedSender<Bytes>,
    link: Arc<Mutex<Link>>,
}

struct Incoming {
    size: Size,
    packet: Packet,
}

impl Video {
    pub fn second() -> Self {
        Self { extra: true, ..Self::default() }
    }

    pub fn add_viewer(&self, id: EndpointId, conn: Connection) {
        // Las versiones anteriores a la 0.9 conocen una sola transmisión y no esperan este byte.
        let which = net::tells_streams(&conn).then_some([self.extra as u8]);
        let (queue, mut frames) = mpsc::unbounded_channel::<Bytes>();
        let (watched, mut checked) = (conn.clone(), Instant::now());
        let path = move || watched.paths().iter().find(|path| path.is_selected()).map(|path| (path.rtt(), path.is_relay()));
        let (rtt, indirect) = path().unwrap_or((Duration::from_millis(100), false));
        let link = Arc::new(Mutex::new(Link::new(rtt, indirect)));
        let confirmed = link.clone();
        tokio::spawn(async move {
            let Ok((mut stream, mut answers)) = conn.open_bi().await else { return };
            // El chat y los avisos pasan antes; la voz ya va por delante de cualquier flujo.
            let _ = stream.set_priority(-1);
            let send = async {
                if let Some(which) = which
                    && stream.write_all(&which).await.is_err()
                {
                    return;
                }
                while let Some(frame) = frames.recv().await {
                    if stream.write_chunk(frame).await.is_err() {
                        return;
                    }
                }
            };
            // Un byte por cuadro recibido.
            let confirm = async {
                let mut bytes = [0; 64];
                while let Ok(Some(count)) = answers.read(&mut bytes).await {
                    let path = if checked.elapsed() > Duration::from_millis(100) { path() } else { None };
                    let mut link = confirmed.lock().unwrap();
                    link.confirm(count, now());
                    if let Some((rtt, indirect)) = path {
                        link.path(rtt, indirect, now());
                        checked = Instant::now();
                    }
                }
            };
            tokio::select! { () = send => {}, () = confirm => {} }
            let _ = stream.finish();
        });
        self.viewers.lock().unwrap().insert(id, Viewer { queue, link });
    }

    pub fn remove_viewer(&self, id: EndpointId) {
        self.viewers.lock().unwrap().remove(&id);
    }

    pub fn viewers(&self) -> usize {
        self.viewers.lock().unwrap().len()
    }

    /// Decide quién recibe cada versión. Devuelve cuántos la liviana, y si alguno es por un relay.
    fn sort(&self, full: bool) -> (usize, bool) {
        let viewers = self.viewers.lock().unwrap();
        let mut links: Vec<_> = viewers.values().map(|viewer| viewer.link.lock().unwrap()).collect();
        sort(&mut links, full, now());
        let light = links.iter().filter(|link| link.light);
        (light.clone().count(), light.clone().any(|link| link.indirect))
    }

    pub fn is_viewer(&self, id: EndpointId) -> bool {
        self.viewers.lock().unwrap().contains_key(&id)
    }

    pub fn is_watching(&self, id: EndpointId) -> bool {
        self.watching.lock().unwrap().contains_key(&id)
    }

    /// A qué volumen suena lo que transmite `id`, o `None` si no se lo mira.
    pub fn volume(&self, id: EndpointId) -> Option<f32> {
        self.watching.lock().unwrap().get(&id).map(|w| w.volume)
    }

    pub fn set_volume(&self, id: EndpointId, volume: f32) {
        if let Some(watched) = self.watching.lock().unwrap().get_mut(&id) {
            watched.volume = volume;
        }
    }

    /// Envía un cuadro a quienes reciben esa versión; `light` vacío, a todos.
    fn send(&self, light: Option<bool>, size: Size, packet: &Packet) -> Delivery {
        let mut frame = Vec::with_capacity(HEADER + packet.data.len());
        frame.extend((packet.data.len() as u32).to_le_bytes());
        frame.push(packet.key as u8);
        frame.extend((size.0 as u16).to_le_bytes());
        frame.extend((size.1 as u16).to_le_bytes());
        frame.extend(packet.time.to_le_bytes());
        frame.extend(&packet.data);
        let frame = Bytes::from(frame);

        let (mut delivery, mut slow, mut count) = (Delivery::default(), 0, 0);
        let mut viewers = self.viewers.lock().unwrap();
        viewers.retain(|_, viewer| {
            if viewer.queue.is_closed() {
                return false;
            }
            let mut link = viewer.link.lock().unwrap();
            if light.is_some_and(|light| light != link.light) {
                return true;
            }
            let one = link.send(packet.key, packet.time, now());
            if one.send {
                let _ = viewer.queue.send(frame.clone());
            }
            count += 1;
            slow += one.slow as usize;
            delivery.wants_key |= one.wants_key;
            delivery.longer |= one.longer;
            true
        });
        let many = count >= MAX_MEMBERS;
        delivery.slow = match light {
            // Si se atrasan casi todos, lo que falta es subida de quien comparte.
            Some(false) => slow * 4 > count * 3,
            // En una clase, la mala conexión de unos pocos no le baja la calidad al resto: a ellos les
            // llegan menos cuadros.
            _ if many => slow * 4 > count,
            _ => slow > 0,
        };
        // Tampoco les gasta los bits a todos en cuadros completos cada vez que uno se pone al día.
        let last_key = &mut self.last_key.lock().unwrap()[light.unwrap_or_default() as usize];
        if packet.key {
            *last_key = Some(Instant::now());
        }
        delivery.wants_key &= !many || last_key.is_none_or(|at| at.elapsed() > KEY_PAUSE);
        delivery
    }

    /// Recibe lo que transmite `id` mientras se lo esté mirando.
    pub async fn receive(&self, id: EndpointId, mut answers: SendStream, mut stream: RecvStream) -> Result<()> {
        loop {
            let mut head = [0; HEADER];
            match stream.read_exact(&mut head).await {
                Err(ReadExactError::FinishedEarly(0)) => return Ok(()), // Dejó de enviar.
                other => other?,
            }
            let length = u32::from_le_bytes(head[..4].try_into()?) as usize;
            let side = |at: usize| u16::from_le_bytes([head[at], head[at + 1]]) as u32;
            let size = (side(5), side(7));
            ensure!(length <= MAX_PACKET, "cuadro demasiado grande");
            ensure!([size.0, size.1].iter().all(|s| (16..=MAX_SIDE).contains(s)), "tamaño inválido");
            let mut data = vec![0; length];
            stream.read_exact(&mut data).await?;
            #[cfg(test)]
            if let limit @ 1.. = self.limit_kbps.load(Relaxed) {
                tokio::time::sleep(Duration::from_secs_f32(length as f32 * 0.008 / limit as f32)).await;
            }
            let packet = Packet { key: head[4] != 0, time: i64::from_le_bytes(head[9..].try_into()?), data };
            let sink = self.watching.lock().unwrap().get(&id).map(|w| w.sink.clone());
            // Si el decodificador no da abasto esto espera, y también se nota en la confirmación.
            let delivered = match sink {
                Some(sink) => sink.send(Incoming { size, packet }).await.is_ok(),
                None => false,
            };
            if !delivered {
                let _ = stream.stop(VarInt::from_u32(0));
                return Ok(());
            }
            answers.write_all(&[1]).await?;
        }
    }
}

/// Lo que se muestra en pantalla sobre una transmisión.
#[derive(Default)]
pub struct Meter {
    pub fps: AtomicU32,
    pub kbps: AtomicU32,
}

struct Counter<'a> {
    meter: &'a Meter,
    since: Instant,
    frames: u32,
    bytes: usize,
}

impl<'a> Counter<'a> {
    fn new(meter: &'a Meter) -> Self {
        Self { meter, since: Instant::now(), frames: 0, bytes: 0 }
    }

    /// Devuelve `true` una vez por segundo, cuando hay cifras nuevas.
    fn count(&mut self, bytes: usize) -> bool {
        self.frames += 1;
        self.bytes += bytes;
        let elapsed = self.since.elapsed().as_secs_f32();
        if elapsed < 1.0 {
            return false;
        }
        self.meter.fps.store((self.frames as f32 / elapsed).round() as u32, Relaxed);
        self.meter.kbps.store((self.bytes as f32 * 0.008 / elapsed) as u32, Relaxed);
        *self = Self::new(self.meter);
        true
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as i64 / 100
}

/// Imágenes pedidas a la GPU, en orden. Con un juego al frente Windows atiende un envío nuestro
/// cada 30 ms, traiga lo que traiga: de a una por envío, el video caía a 30 FPS o menos. Por eso
/// mientras hay uno en camino las siguientes se juntan y salen todas en el próximo.
#[derive(Default)]
struct Underway {
    asked: VecDeque<usize>,
    sent: Option<Sent>,
    done: VecDeque<usize>,
    /// Envíos seguidos que salieron en su turno.
    quick: u32,
}

struct Sent {
    mark: Mark,
    at: Instant,
    pictures: VecDeque<usize>,
}

impl Underway {
    fn has_room(&self) -> bool {
        let sent = self.sent.as_ref().map_or(0, |sent| sent.pictures.len());
        self.asked.len() + sent + self.done.len() < UNDERWAY
    }

    /// Junta lo terminado y envía lo pedido. `true` si la GPU va al día.
    fn advance(&mut self, gpu: &Gpu) -> Result<bool> {
        if let Some(sent) = &mut self.sent
            && sent.mark.reached(0)
        {
            self.quick = if sent.at.elapsed() < TICK * 3 / 2 { self.quick + 1 } else { 0 };
            self.done.append(&mut sent.pictures);
            self.sent = None;
        }
        if self.sent.is_none() && !self.asked.is_empty() {
            let mark = gpu.mark(D3D11_CONTEXT_TYPE_VIDEO)?;
            self.sent = Some(Sent { mark, at: Instant::now(), pictures: std::mem::take(&mut self.asked) });
        }
        Ok(self.quick >= 10)
    }

    /// La próxima terminada: la última si la GPU va al día, esperándola hasta `patience`; y si no de
    /// a una por turno, porque salen varias juntas.
    fn next(&mut self, gpu: &Gpu, patience: Duration) -> Result<Option<usize>> {
        let since = Instant::now();
        while self.advance(gpu)? {
            if self.sent.is_none() || since.elapsed() >= patience {
                return Ok(self.done.drain(..).next_back());
            }
            thread::sleep(Duration::from_micros(200));
        }
        Ok(self.done.pop_front())
    }

    /// Como `next`, para quien trabaja en la misma GPU que la dibuja: si va al día no hace falta que
    /// esté terminada, porque la GPU respeta el orden.
    fn next_here(&mut self, gpu: &Gpu) -> Result<Option<usize>> {
        if self.advance(gpu)?
            && let Some(sent) = &self.sent
        {
            self.done.clear();
            return Ok(sent.pictures.back().copied());
        }
        self.next(gpu, Duration::ZERO)
    }
}

/// Las últimas imágenes de un video, en texturas que la ventana puede abrir.
struct Reel {
    size: Size,
    pictures: Vec<ID3D11Texture2D>,
    ids: Vec<SharedId>,
    next: usize,
    underway: Underway,
}

impl Reel {
    fn new(gpu: &Gpu, size: Size) -> Result<Self> {
        let made = (0..REEL).map(|_| SharedId::create(gpu, size)).collect::<Result<Vec<_>>>()?;
        let (pictures, ids) = made.into_iter().unzip();
        Ok(Self { size, pictures, ids, next: 0, underway: Underway::default() })
    }

    /// Pide una imagen con `draw`. Si la GPU está muy atrasada se saltea, y devuelve `false`.
    fn ask(&mut self, draw: impl FnOnce(&ID3D11Texture2D) -> Result<()>) -> Result<bool> {
        if !self.underway.has_room() {
            return Ok(false);
        }
        draw(&self.pictures[self.next])?;
        self.underway.asked.push_back(self.next);
        self.next = (self.next + 1) % REEL;
        Ok(true)
    }

    /// Deja en `screen` la próxima terminada. `false` si no hay ninguna nueva.
    fn show(&mut self, gpu: &Gpu, screen: &Screen, patience: Duration) -> Result<bool> {
        let Some(done) = self.underway.next(gpu, patience)? else { return Ok(false) };
        *screen.picture.lock().unwrap() = Some((self.ids[done], self.size));
        Ok(true)
    }
}

// --- Transmitir ---

/// Mi pantalla en la sala. Se deja de transmitir al soltarlo.
pub struct Broadcast {
    room: Arc<Room>,
    /// Es la segunda, además de la principal.
    pub extra: bool,
    pub source: Source,
    stop: Arc<AtomicBool>,
    replaced: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Lo que se transmite, para verlo uno mismo.
    pub screen: Arc<Screen>,
    failure: Arc<Mutex<Option<String>>>,
    sound: Option<StreamSound>,
}

impl Broadcast {
    /// `height`: líneas de la imagen, o `None` para la resolución original.
    pub fn start(room: Arc<Room>, source: Source, height: Option<u32>, sound: Sound, extra: bool) -> Self {
        if !extra {
            room.set_camera(matches!(source, Source::Camera(_)));
        }
        let (stop, screen) = (Arc::new(AtomicBool::new(false)), Arc::new(Screen::default()));
        let (failure, replaced) = (Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let thread = {
            let (room, stop, screen, failure) = (room.clone(), stop.clone(), screen.clone(), failure.clone());
            let replaced = replaced.clone();
            thread::Builder::new().name("transmitir".into()).spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(e) = broadcast(&room, source, height, extra, &stop, &screen) {
                    eprintln!("[video] se detuvo la transmisión: {e:#}");
                    *failure.lock().unwrap() = Some(e.to_string());
                }
                if !replaced.load(Relaxed) {
                    announce(&room, extra, None);
                }
            })
        };
        let sound = StreamSound::start(room.clone(), sound);
        let thread = Some(thread.expect("crear hilo de video"));
        Self { room, extra, source, stop, replaced, thread, screen, failure, sound }
    }

    /// Deja de transmitir sin avisar, porque otra sigue en su lugar: quien la miraba no se entera.
    pub fn hand_over(mut self) {
        self.replaced.store(true, Relaxed);
        self.sound = None;
    }

    pub fn set_sound(&mut self, sound: Sound) {
        drop(self.sound.take());
        self.sound = StreamSound::start(self.room.clone(), sound);
    }

    pub fn sound_failed(&self) -> bool {
        self.sound.as_ref().is_some_and(StreamSound::failed)
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().clone()
    }

    pub fn viewers(&self) -> usize {
        self.room.video_of(self.extra).viewers()
    }
}

fn announce(room: &Room, extra: bool, size: Option<Size>) {
    if extra { room.set_extra(size) } else { room.set_sharing(size) }
}

impl Drop for Broadcast {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn broadcast(
    room: &Room,
    source: Source,
    height: Option<u32>,
    extra: bool,
    stop: &AtomicBool,
    screen: &Screen,
) -> Result<()> {
    // Los relojes de Windows avanzan de a 15 ms salvo que se pida lo contrario.
    unsafe { timeBeginPeriod(1) };
    let camera = matches!(source, Source::Camera(_));
    let (mut quality, mut open) = (None, None);
    let mut failing: Option<Instant> = None;
    let result = loop {
        let began = Instant::now();
        // La primera vuelta corre aunque nadie mire: así un problema se ve al compartir.
        let done = transmit(room, source, height, extra, stop, screen, &mut quality, &mut open);
        // Una cámara tarda en abrir, así que para cambiar de tamaño sigue abierta. Lo demás se abre
        // de nuevo: si no cambia nada en pantalla, no llegaría la primera imagen.
        if !camera || !matches!(done, Ok(Pause::Resize)) {
            open = None;
        }
        match done {
            Ok(Pause::Resize) => continue,
            Ok(Pause::Idle) => {
                quality = None;
                failing = None;
            }
            // Un reinicio del driver o un cambio de modo de pantalla se arreglan solos: si venía
            // funcionando, se insiste un rato. Quien mira queda esperando la próxima imagen.
            Err(e) if room.is_sharing(extra) && still_there(source) && !stop.load(Relaxed) => {
                eprintln!("[video] se reintenta la transmisión: {e:#}");
                if began.elapsed() > Duration::from_secs(10) {
                    failing = None;
                }
                if failing.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(10) {
                    break Err(e);
                }
                thread::sleep(Duration::from_millis(300));
                continue;
            }
            Err(e) => break Err(e),
        }
        screen.meter.fps.store(0, Relaxed);
        screen.light.store(0, Relaxed);
        room.changed();
        while room.video_of(extra).viewers() == 0 && !screen.is_seen() && !stop.load(Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        if stop.load(Relaxed) {
            break Ok(());
        }
    };
    unsafe { timeEndPeriod(1) };
    result
}

/// Por qué se interrumpió la captura.
enum Pause {
    /// La detuvieron, o nadie mira.
    Idle,
    /// Hay que seguir enseguida con otro tamaño de imagen.
    Resize,
}

/// La versión para quienes no llegan a recibir la principal. Sale de las mismas imágenes.
struct Light {
    id: u32,
    size: Size,
    encoder: Encoder,
    converter: Converter,
    surfaces: Vec<ID3D11Texture2D>,
    newest: usize,
    stale: bool,
    credits: u32,
    want_key: bool,
    since: Instant,
}

/// Para pasarlo entre hilos: la GPU de video está protegida para usarse desde varios.
struct Shared<T>(T);
unsafe impl<T> Send for Shared<T> {}

impl<T> Shared<T> {
    fn get(self) -> T {
        self.0
    }
}

impl Light {
    /// Abrir un codificador lleva hasta 80 ms: aparte, quienes reciben la principal no lo notan.
    fn open(gpu: &Gpu, full: Size, size: Size, bitrate: u32, id: u32, signals: &Signals) -> JoinHandle<Result<Shared<Self>>> {
        let (gpu, signals) = (Shared(gpu.clone()), signals.clone());
        thread::spawn(move || {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
            Self::new(&gpu.get(), full, size, bitrate, id, &signals).map(Shared)
        })
    }

    fn close(self) {
        let light = Shared(self);
        thread::spawn(move || drop(light.get()));
    }

    fn new(gpu: &Gpu, full: Size, size: Size, bitrate: u32, id: u32, signals: &Signals) -> Result<Self> {
        Ok(Self {
            id,
            size,
            encoder: Encoder::new(gpu, size, bitrate, id, signals.clone())?,
            converter: Converter::resize(gpu, full, size)?,
            surfaces: surfaces(gpu, size, 6)?,
            newest: 0,
            stale: true,
            credits: 0,
            want_key: true,
            since: Instant::now(),
        })
    }

    fn feed(&mut self, picture: &ID3D11Texture2D) -> Result<()> {
        if self.credits == 0 {
            return Ok(());
        }
        if std::mem::take(&mut self.stale) {
            self.newest = (self.newest + 1) % self.surfaces.len();
            self.converter.run(picture, 0, self.converter.input(), &self.surfaces[self.newest])?;
        }
        self.credits -= 1;
        self.encoder.feed(&self.surfaces[self.newest], now(), self.want_key)
    }
}

type Signals = sync_mpsc::Sender<(u32, Signal)>;

fn surfaces(gpu: &Gpu, size: Size, count: usize) -> Result<Vec<ID3D11Texture2D>> {
    let plain = D3D11_RESOURCE_MISC_FLAG(0);
    (0..count).map(|_| gpu.texture(size, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET, plain)).collect()
}

/// Captura y envía a 60 cuadros por segundo hasta que se detenga o nadie mire por un rato.
/// Si solo mira uno mismo, captura pero no codifica.
#[allow(clippy::too_many_arguments)]
fn transmit(
    room: &Room,
    source: Source,
    height: Option<u32>,
    extra: bool,
    stop: &AtomicBool,
    screen: &Screen,
    quality: &mut Option<Quality>,
    open: &mut Option<(Gpu, Capture)>,
) -> Result<Pause> {
    if open.is_none() {
        *open = Some(Capture::start(source)?);
    }
    let (gpu, capture) = open.as_mut().context("sin captura")?;
    let gpu = &*gpu;
    let first = first_frame(capture, stop)?;
    let full = output_size(first.visible, height);
    let camera = matches!(source, Source::Camera(_));
    let class = !camera && room.scope() == Scope::Education;
    let target = |viewers| match () {
        _ if camera => camera_bitrate(viewers),
        _ => screen_bitrate(full, viewers, if class { CLASS_UPLOAD } else { UPLOAD }),
    };
    let fit_size = |full, now, bitrate| fit_size(full, now, if class { bitrate * CLASS_DETAIL } else { bitrate });
    let least = if class { CLASS_MIN } else { MIN_BITRATE };
    let viewers = room.video_of(extra).viewers();
    let quality = quality.get_or_insert_with(|| Quality::new(target(viewers), least, viewers, false));
    // Al empezar va con poco y sube enseguida: el tamaño es el que corresponde a donde va a llegar.
    let size = fit_size(full, quality.size, if quality.size.is_some() { quality.bitrate } else { quality.target });
    quality.size = Some(size);
    let (signals_tx, signals) = sync_mpsc::channel();
    let mut encoder = Encoder::new(gpu, size, quality.bitrate, 0, signals_tx.clone())?;
    let mut converter = Converter::to_yuv(gpu, texture_size(&first.texture), size)?;
    // Además de las que están en camino, la que se envía y las que retiene el codificador.
    let surfaces = surfaces(gpu, size, UNDERWAY + 4)?;
    converter.run(&first.texture, 0, first.visible, &surfaces[0])?;
    drop(first);
    announce(room, extra, Some(size));
    let video = room.video_of(extra);

    let mut counter = Counter::new(&screen.meter);
    let (mut preview, mut stale) = (None, true);
    let (mut current, mut credits, mut want_key) = (0, 0, true);
    let (mut newest, mut underway) = (0, Underway::default());
    let mut next = Instant::now();
    let (mut watched, started) = (Instant::now(), Instant::now());
    let (mut light, mut lower, mut ids): (Option<Light>, Option<Quality>, u32) = (None, None, 0);
    let mut opening: Option<JoinHandle<Result<Shared<Light>>>> = None;
    let mut early = 0; // Cuadros que pidió antes de terminar de abrirse.
    // Una GPU que no puede con dos: queda la principal para todos, con menos cuadros a quien no llega.
    let mut only_one = false;
    let fails = |e: anyhow::Error| eprintln!("[video] sin versión liviana: {e:#}");
    loop {
        // El codificador avisa apenas termina: el cuadro sale sin esperar al siguiente turno.
        let wait = next.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            match signals.recv_timeout(wait) {
                Ok((0, Signal::NeedInput)) => credits += 1,
                Ok((0, Signal::HaveOutput)) => {
                    let Some(packet) = encoder.take()? else { continue };
                    want_key &= !packet.key;
                    let delivery = video.send((!only_one).then_some(false), size, &packet);
                    want_key |= delivery.wants_key;
                    if delivery.longer {
                        quality.forget();
                    }
                    // Si no mira nadie no hay nada que aprender de la conexión.
                    if video.viewers() > screen.light.load(Relaxed) as usize
                        && let Some(bitrate) = quality.adapt(delivery.slow, Instant::now())
                    {
                        encoder.set_bitrate(bitrate);
                    }
                    let settled = started.max(quality.since).elapsed() > Duration::from_secs(3);
                    if settled && fit_size(full, quality.size, quality.bitrate) != size {
                        return Ok(Pause::Resize);
                    }
                    if counter.count(packet.data.len()) {
                        room.changed();
                    }
                }
                Ok((id, Signal::NeedInput)) if opening.is_some() && id == ids => early += 1,
                Ok((id, signal)) => {
                    // Puede ser el último aviso de una que ya no está.
                    let Some(version) = light.as_mut().filter(|light| light.id == id) else { continue };
                    if matches!(signal, Signal::NeedInput) {
                        version.credits += 1;
                        continue;
                    }
                    let packet = match version.encoder.take() {
                        Ok(Some(packet)) => packet,
                        Ok(None) => continue,
                        Err(e) => {
                            fails(e);
                            (light, only_one) = (None, true);
                            continue;
                        }
                    };
                    version.want_key &= !packet.key;
                    let delivery = video.send(Some(true), version.size, &packet);
                    version.want_key |= delivery.wants_key;
                    if delivery.longer && let Some(lower) = &mut lower {
                        lower.forget();
                    }
                    if let Some(bitrate) = lower.as_mut().and_then(|q| q.adapt(delivery.slow, Instant::now())) {
                        version.encoder.set_bitrate(bitrate);
                    }
                    // Si nadie recibe la principal, esto es lo que se transmite.
                    if video.viewers() == screen.light.load(Relaxed) as usize && counter.count(packet.data.len()) {
                        room.changed();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("se detuvo el codificador"),
            }
            continue;
        }

        next += TICK;
        if next < Instant::now() {
            next = Instant::now(); // El equipo se quedó pausado: no se recuperan turnos viejos.
        }
        if stop.load(Relaxed) {
            return Ok(Pause::Idle);
        }
        if video.viewers() > 0 {
            watched = Instant::now();
        }
        // Con más gente mirando, a cada uno le toca menos.
        let viewers = video.viewers();
        let goal = target(viewers);
        if viewers > 0 && quality.aim(goal, viewers, false, Instant::now()) {
            encoder.set_bitrate(quality.bitrate);
        }
        let on_light = if only_one {
            0
        } else {
            let (count, indirect) = video.sort(lower.as_ref().is_some_and(|l| l.bitrate >= quality.bitrate));
            if let Some(opened) = opening.take_if(|opening| opening.is_finished()) {
                match opened.join().unwrap_or_else(|_| bail!("se cayó al abrirla")) {
                    Ok(new) => {
                        let new = Light { credits: std::mem::take(&mut early), ..new.get() };
                        light.replace(new).into_iter().for_each(Light::close);
                    }
                    Err(e) => {
                        fails(e);
                        only_one = true;
                    }
                }
                if let (Some(light), Some(lower)) = (&light, &lower) {
                    light.encoder.set_bitrate(lower.bitrate);
                }
            }
            if count == 0 {
                light.take().into_iter().for_each(Light::close);
                lower = None;
            } else {
                let now = Instant::now();
                let lower = lower.get_or_insert_with(|| Quality::new(goal, least, count, indirect));
                let falls = lower.aim(goal, count, indirect, now);
                let wanted = fit_size(size, lower.size, lower.bitrate);
                let settled = |light: &Light| light.since.max(lower.since).elapsed() > Duration::from_secs(3);
                if opening.is_none() && light.as_ref().is_none_or(|light| light.size != wanted && settled(light)) {
                    (ids, early) = (ids + 1, 0);
                    lower.size = Some(wanted);
                    opening = Some(Light::open(gpu, size, wanted, lower.bitrate, ids, &signals_tx));
                } else if let (true, Some(light)) = (falls, &light) {
                    light.encoder.set_bitrate(lower.bitrate);
                }
            }
            count
        };
        if screen.light.swap(on_light as u32, Relaxed) != on_light as u32 {
            room.changed();
        }
        let alone = watched.elapsed() > Duration::from_secs(2);
        if alone {
            if !screen.is_seen() {
                return Ok(Pause::Idle);
            }
            if !quality.is_new(target(0)) {
                // Quien llegue no tiene por qué heredar la calidad del que se fue.
                *quality = Quality::new(target(0), least, 0, false);
                return Ok(Pause::Resize);
            }
            counter = Counter::new(&screen.meter);
            if screen.meter.fps.swap(0, Relaxed) != 0 {
                room.changed();
            }
        }
        if underway.has_room() && let Some(Frame { texture, visible, .. }) = &capture.latest()? {
            let input = texture_size(texture);
            if converter.input() != input {
                converter = Converter::to_yuv(gpu, input, size)?;
            }
            newest = (newest + 1) % surfaces.len();
            converter.run(texture, 0, *visible, &surfaces[newest])?;
            underway.asked.push_back(newest);
        }
        // El codificador hace de a una: con la GPU atrasada, una sin terminar frenaría a las de atrás.
        if let Some(done) = underway.next_here(gpu)? {
            (current, stale) = (done, true);
            if let Some(light) = &mut light {
                light.stale = true;
            }
        }
        // Sin cambios en pantalla se repite el último: el ritmo es siempre de 60.
        if credits > 0 && !alone && (viewers > on_light || viewers == 0) {
            credits -= 1;
            encoder.feed(&surfaces[current], now(), want_key)?;
        }
        if let Some(Err(e)) = light.as_mut().map(|light| light.feed(&surfaces[current])) {
            fails(e);
            (light, only_one) = (None, true);
        }
        // Después de entregar el cuadro, para no demorar a los demás.
        if !screen.is_seen() {
            preview = None;
            *screen.picture.lock().unwrap() = None;
        } else if !screen.failed.load(Relaxed) {
            match show_own(gpu, &surfaces[current], size, &mut stale, &mut preview, screen) {
                Ok(false) => {}
                Ok(true) => room.changed(),
                // La transmisión vale más que verla uno mismo.
                Err(e) => {
                    eprintln!("[video] sin vista previa: {e:#}");
                    screen.failed.store(true, Relaxed);
                }
            }
        }
    }
}

/// Deja en `screen` lo mismo que se envía, si hay algo nuevo. No espera a la GPU: lo que falte
/// terminar se ve en el próximo turno.
// shortcut: si el monitor compartido está en otra GPU que la ventana, esta no puede abrirla y la
// vista previa queda en espera; resolverlo exige copiar la imagen por la memoria del equipo.
fn show_own(
    gpu: &Gpu,
    picture: &ID3D11Texture2D,
    size: Size,
    stale: &mut bool,
    preview: &mut Option<(Converter, Reel)>,
    screen: &Screen,
) -> Result<bool> {
    if preview.is_none() {
        *preview = Some((Converter::to_rgb(gpu, size, size)?, Reel::new(gpu, size)?));
        *stale = true; // Aunque la pantalla compartida esté quieta.
    }
    let (converter, reel) = preview.as_mut().context("sin vista previa")?;
    if *stale {
        *stale = !reel.ask(|target| converter.run(picture, 0, size, target))?;
    }
    reel.show(gpu, screen, Duration::ZERO)
}

/// El mayor tamaño que se ve bien con `bitrate`: con pocos bits, una imagen más chica y nítida
/// gana a una grande llena de manchas.
fn fit_size(full: Size, now: Option<Size>, bitrate: u32) -> Size {
    let pixels = |size: Size| size.0 * size.1;
    let smaller = LEVELS.iter().filter(|h| **h < full.1).map(|h| output_size(full, Some(*h)));
    let mut smallest = full;
    for size in std::iter::once(full).chain(smaller) {
        // Para volver a agrandar pide margen; si no, iría y vendría.
        let grows = now.is_some_and(|now| pixels(size) > pixels(now));
        let needed = pixels(size) as f32 * FPS as f32 * if grows { 0.032 } else { 0.02 };
        if needed <= bitrate as f32 {
            return size;
        }
        smallest = size;
    }
    smallest
}

fn first_frame(capture: &mut Capture, stop: &AtomicBool) -> Result<Frame> {
    // Algunas cámaras demoran varios segundos en dar la primera.
    let patience = if matches!(capture, Capture::Camera(_)) { 10 } else { 3 };
    let deadline = Instant::now() + Duration::from_secs(patience);
    while Instant::now() < deadline && !stop.load(Relaxed) {
        if let Some(frame) = capture.latest()? {
            return Ok(frame);
        }
        thread::sleep(Duration::from_millis(5));
    }
    bail!("no llega imagen de lo que elegiste")
}

/// Nunca agranda, respeta el máximo del códec y deja lados pares, que H.264 exige.
pub fn output_size(source: Size, height: Option<u32>) -> Size {
    let (w, h) = (source.0 as f32, source.1 as f32);
    let scale = (height.unwrap_or(u32::MAX) as f32 / h).min(MAX_SIDE as f32 / w.max(h)).min(1.0);
    let even = |side: f32| ((side * scale).round() as u32 & !1).clamp(160, MAX_SIDE);
    (even(w), even(h))
}

/// 8 Mbps en 1080p, 14 en 1440p y 32 en 4K.
pub fn bitrate_for(size: Size) -> u32 {
    (size.0 as f32 * size.1 as f32 * FPS as f32 * 0.064).clamp(4e6, 32e6) as u32
}

/// Lo que usa una pantalla compartida por cada persona que la mira.
fn screen_bitrate(size: Size, viewers: usize, upload: u32) -> u32 {
    (upload / viewers.max(1) as u32).min(bitrate_for(size))
}

/// Lo que usa la cámara por cada persona que la mira. Entre todas, hasta 10 Mbps: en una sala llena
/// se ve en tarjetas chicas, y a 4 Mbps cada una no alcanzaría casi ninguna conexión.
fn camera_bitrate(viewers: usize) -> u32 {
    (10_000_000 / viewers.max(1) as u32).min(4_000_000)
}

// --- Mirar ---

/// La pantalla de otra persona. Se deja de recibir al soltarlo.
pub struct Watching {
    pub feed: Feed,
    pub screen: Arc<Screen>,
    pub volume: f32,
    pub muted: bool,
    room: Arc<Room>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
pub struct Screen {
    /// Textura donde está el último cuadro, para abrirla desde la ventana.
    pub picture: Mutex<Option<(SharedId, Size)>>,
    pub meter: Meter,
    /// Cuántos reciben la versión liviana, porque no llegan a la principal. Solo para la propia.
    pub light: AtomicU32,
    /// No se pudo mostrar en este equipo.
    pub failed: AtomicBool,
    /// Cuándo la mostró la ventana por última vez. Solo cuenta para la propia.
    seen: AtomicI64,
    #[cfg(test)]
    lags: Mutex<Vec<f32>>,
}

impl Screen {
    pub fn saw(&self) {
        self.seen.store(now(), Relaxed);
    }

    /// Minimizada, la ventana no dibuja; visible, lo hace al menos cada 3 segundos.
    fn is_seen(&self) -> bool {
        now() - self.seen.load(Relaxed) < 5000 * MS
    }
}

impl Watching {
    pub fn start(room: Arc<Room>, feed: Feed) -> Self {
        let (sink, packets) = mpsc::channel(WAITING);
        room.video_of(feed.extra).watching.lock().unwrap().insert(feed.from, Watched { sink, volume: 1.0 });
        room.ask_to_watch(feed, true);
        let screen = Arc::new(Screen::default());
        let thread = {
            let (room, screen) = (room.clone(), screen.clone());
            thread::Builder::new().name("mirar".into()).spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let mut packets = packets;
                let mut failing = None;
                // Al dejar de mirar hay que salir aunque siga fallando: la ventana espera a este hilo.
                while room.video_of(feed.extra).is_watching(feed.from)
                    && let Err(e) = show(&room, &screen, &mut packets, &mut failing)
                {
                    eprintln!("[video] se reinicia la imagen: {e:#}");
                    if failing.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
                        // Cada intento pide un cuadro completo, y eso empeora lo que ven los demás.
                        screen.failed.store(true, Relaxed);
                        *screen.picture.lock().unwrap() = None;
                        room.ask_to_watch(feed, false);
                        room.changed();
                        break;
                    }
                    // Con un cuadro completo nuevo se puede retomar desde cero.
                    thread::sleep(Duration::from_millis(300));
                    room.ask_to_watch(feed, true);
                }
            })
        };
        Self { feed, screen, volume: 1.0, muted: false, room, thread: Some(thread.expect("crear hilo de video")) }
    }

    /// Hay que llamarlo después de cambiar `volume` o `muted`.
    pub fn apply_volume(&self) {
        let volume = if self.muted { 0.0 } else { gain(self.volume * 100.0) };
        self.room.video_of(self.feed.extra).set_volume(self.feed.from, volume);
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.room.video_of(self.feed.extra).watching.lock().unwrap().remove(&self.feed.from);
        self.room.ask_to_watch(self.feed, false);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Decodifica y deja cada cuadro en una textura compartida con la ventana. `failing` dice desde
/// cuándo no se logra, y se borra con el primer cuadro que sale bien.
fn show(
    room: &Room,
    screen: &Screen,
    packets: &mut mpsc::Receiver<Incoming>,
    failing: &mut Option<Instant>,
) -> Result<()> {
    let gpu = Gpu::for_video()?;
    let mut counter = Counter::new(&screen.meter);
    let mut current: Option<(Size, Decoder, Reel)> = None;
    // Hasta que salga la primera imagen de otro tamaño, la ventana sigue con la última de estas.
    let mut previous = None;
    let mut converter: Option<Converter> = None;
    while let Some(Incoming { size, packet }) = packets.blocking_recv() {
        if current.as_ref().is_none_or(|(s, ..)| *s != size) {
            if !packet.key {
                continue;
            }
            previous = current.replace((size, Decoder::new(&gpu, size)?, Reel::new(&gpu, size)?));
            converter = None;
        }
        let (_, decoder, reel) = current.as_mut().context("sin decodificador")?;
        let behind = packets.len() > 2;
        decoder.decode(&packet.data, packet.time, |texture, slice, _time| {
            let coded = texture_size(texture);
            if converter.as_ref().is_none_or(|c| c.input() != coded) {
                converter = Some(Converter::to_rgb(&gpu, coded, size)?);
            }
            let converter = converter.as_ref().context("sin conversor")?;
            // Si vienen varios atrás hay que decodificarlos todos, pero alcanza con mostrar el último.
            if !behind {
                reel.ask(|target| converter.run(texture, slice, size, target))?;
            }
            if reel.show(&gpu, screen, if behind { Duration::ZERO } else { PATIENCE })? {
                previous = None;
            }
            *failing = None;
            #[cfg(test)]
            screen.lags.lock().unwrap().push((now() - _time) as f32 / 1e4);
            Ok(())
        })?;
        counter.count(packet.data.len());
        room.changed();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Kind, Net};
    use iroh::address_lookup::memory::MemoryLookup;
    use windows::{
        Win32::{
            Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::{Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, Gdi::*},
            UI::{HiDpi::*, WindowsAndMessaging::*},
        },
        core::w,
    };

    #[test]
    fn sizes_and_bitrates() {
        assert_eq!(output_size((2560, 1440), Some(1080)), (1920, 1080));
        assert_eq!(output_size((1920, 1080), None), (1920, 1080));
        assert_eq!(output_size((1280, 720), Some(1080)), (1280, 720), "no agranda");
        assert_eq!(output_size((5120, 1440), None), (4096, 1152), "máximo de H.264");
        assert_eq!(output_size((1001, 601), None), (1000, 600), "lados pares");
        assert_eq!(bitrate_for((1920, 1080)) / 1_000_000, 7);
        assert_eq!(bitrate_for((3840, 2160)) / 1_000_000, 31);
        assert_eq!(screen_bitrate((1920, 1080), 1, UPLOAD), bitrate_for((1920, 1080)));
        assert!(screen_bitrate((3840, 2160), 9, UPLOAD) * 9 <= UPLOAD);
        let four = screen_bitrate((3840, 2160), 4, UPLOAD);
        assert_eq!(fit_size((3840, 2160), None, four), (3840, 2160), "4K sigue en 4K con cuatro mirando");
        assert_eq!(fit_size((1920, 1080), None, screen_bitrate((1920, 1080), 49, CLASS_UPLOAD) * CLASS_DETAIL), (1920, 1080));
    }

    #[test]
    fn picture_shrinks_only_when_starved() {
        let full = (1920, 1080);
        assert_eq!(fit_size(full, None, 8_000_000), full);
        assert_eq!(fit_size(full, Some(full), 2_600_000), full, "primero baja la calidad");
        assert_eq!(fit_size(full, Some(full), 2_000_000), (1280, 720));
        assert_eq!(fit_size(full, Some((1280, 720)), 3_000_000), (1280, 720), "no va y viene");
        assert_eq!(fit_size(full, Some((1280, 720)), 4_100_000), full);
        assert_eq!(fit_size(full, Some((1280, 720)), MIN_BITRATE), (960, 540));
        assert_eq!(fit_size((3840, 2160), Some((3840, 2160)), 6_000_000), (2560, 1440));
        assert_eq!(fit_size((800, 400), None, MIN_BITRATE), (800, 400), "lo chico queda igual");
    }

    /// Un equipo que no puede mostrar video: lo dice, deja de pedirlo y no traba la ventana.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_picture_that_never_works_gives_up() {
        let net = Net::Local(MemoryLookup::new());
        let room = Room::create(Kind::Room, "", crate::code::generate(), "Ana", net, Arc::new(|| {})).await.unwrap();
        let id = room.id();
        // Ninguna GPU acepta una imagen sin tamaño. Como en la red, siempre hay un cuadro en espera.
        let watch = || {
            let watching = Watching::start(room.clone(), id.into());
            let sink = room.video.watching.lock().unwrap()[&id].sink.clone();
            let bad = || Incoming { size: (0, 0), packet: Packet { key: true, time: 0, data: Vec::new() } };
            let feeder = thread::spawn(move || while sink.blocking_send(bad()).is_ok() {});
            (watching, feeder)
        };
        let close = |watching: Watching, feeder: JoinHandle<()>| {
            let (tx, rx) = sync_mpsc::channel();
            thread::spawn(move || {
                drop(watching);
                feeder.join().unwrap();
                tx.send(())
            });
            rx.recv_timeout(Duration::from_secs(3)).expect("al cerrar se traba la ventana");
        };

        let (watching, feeder) = watch();
        thread::sleep(Duration::from_millis(500));
        assert!(!watching.screen.failed.load(Relaxed), "una falla suelta se reintenta");
        close(watching, feeder);

        let (watching, feeder) = watch();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !watching.screen.failed.load(Relaxed) {
            assert!(Instant::now() < deadline, "sigue intentando sin avisar");
            thread::sleep(Duration::from_millis(50));
        }
        close(watching, feeder);
        room.leave().await;
    }

    /// Un juego le quita la GPU a quien mira durante 200 ms: no es motivo para bajar la calidad.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stall_while_decoding_is_not_a_slow_link() {
        let (ana, beto) = pair(Net::Local(MemoryLookup::new())).await;
        let (sink, mut packets) = mpsc::channel(WAITING);
        beto.video.watching.lock().unwrap().insert(ana.id(), Watched { sink, volume: 1.0 });
        beto.ask_to_watch(ana.id().into(), true);
        while ana.video.viewers() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::spawn(async move {
            for frame in 0.. {
                if packets.recv().await.is_none() {
                    return;
                }
                if frame == 60 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        });
        let mut turn = tokio::time::interval(TICK);
        for frame in 0..120 {
            turn.tick().await;
            let delivery = ana.video.send(None, (1920, 1080), &Packet { key: frame == 0, time: now(), data: vec![0; 1000] });
            assert!(!delivery.slow, "cuadro {frame}: lo toma por una conexión lenta");
        }
        ana.leave().await;
        beto.leave().await;
    }

    /// Lo que usó este proceso de todos los núcleos, en segundos.
    fn cpu() -> f64 {
        use windows::Win32::{Foundation::FILETIME, System::Threading::{GetCurrentProcess, GetProcessTimes}};
        let mut t = [FILETIME::default(); 4];
        let [a, b, kernel, user] = &mut t;
        unsafe { GetProcessTimes(GetCurrentProcess(), a, b, kernel, user).unwrap() };
        [t[2], t[3]].iter().map(|t| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7).sum()
    }

    /// Los 49 alumnos miran la pantalla del profesor, y a uno no le alcanza internet:
    /// `cargo test --release fifty_watch -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn a_class_of_fifty_watches_one_screen() {
        let rooms = crate::net::tests::class(&Net::Local(MemoryLookup::new())).await;
        let teacher = rooms[0].clone();
        rooms[1].video.limit_kbps.store(200, Relaxed);
        let mut students = Vec::new();
        for room in &rooms[1..] {
            let (sink, mut packets) = mpsc::channel(WAITING);
            room.video.watching.lock().unwrap().insert(teacher.id(), Watched { sink, volume: 1.0 });
            room.ask_to_watch(teacher.id().into(), true);
            students.push(tokio::spawn(async move {
                let mut delays = Vec::new();
                while let Some(incoming) = packets.recv().await {
                    delays.push((now() - incoming.packet.time) as f32 / MS as f32);
                }
                delays
            }));
        }
        while teacher.video.viewers() < rooms.len() - 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        const SECONDS: u32 = 10;
        let bitrate = screen_bitrate((1920, 1080), rooms.len() - 1, CLASS_UPLOAD);
        let (before, busy, started) = (crate::net::tests::sent(&teacher), cpu(), Instant::now());
        let mut turn = tokio::time::interval(TICK);
        let (mut slow, mut keys, mut key) = (0, 0, true);
        for frame in 0..SECONDS * FPS {
            turn.tick().await;
            keys += key as u32;
            let packet = Packet { key, time: now(), data: vec![7; (bitrate / 8 / FPS) as usize] };
            let delivery = teacher.video.send(None, (1920, 1080), &packet);
            if delivery.slow {
                eprint!("{frame} ");
            }
            slow += (delivery.slow && frame > FPS) as u32; // Al empezar los 49 a la vez, el equipo se atora.
            key = delivery.wants_key;
        }
        let took = started.elapsed().as_secs_f64();
        let up = (crate::net::tests::sent(&teacher) - before) as f64 * 8.0 / 1e6 / took;
        eprintln!("a cada uno {} kbps; sube {up:.1} Mbps; {:.1} núcleos entre los 50", bitrate / 1000, (cpu() - busy) / took);
        eprintln!("cuadros completos: {keys}; veces que habría bajado la calidad: {slow}");
        for room in &rooms {
            room.leave().await;
        }
        for room in &rooms[1..] {
            room.video.watching.lock().unwrap().clear();
        }
        let mut worst = (u32::MAX, 0.0_f32);
        for (i, student) in students.into_iter().enumerate() {
            let mut delays = student.await.unwrap();
            let (count, p95) = (delays.len() as u32, percentile(&mut delays, 0.95));
            if i == 0 {
                eprintln!("al de la mala conexión le llegaron {count} cuadros");
                continue;
            }
            worst = (worst.0.min(count), worst.1.max(p95));
        }
        eprintln!("al peor de los demás: {} de {} cuadros, retraso p95 {:.0} ms", worst.0, SECONDS * FPS, worst.1);
        assert!(slow == 0 && worst.0 > SECONDS * FPS * 3 / 4, "{worst:?}, {slow}");
    }

    fn clock_ms() -> u32 {
        (now() / 10_000) as u32 & 0xFFFF
    }

    /// Ventana que pinta la hora en 16 bloques blancos o negros sobre un fondo que se mueve.
    struct Clock {
        window: isize,
        size: Size,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<i32>>,
    }

    impl Clock {
        /// `noisy` llena el fondo de ruido, lo más pesado de codificar: usa todo el bitrate.
        fn open(width: i32, height: i32, noisy: bool) -> Self {
            unsafe extern "system" fn procedure(w: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
                unsafe { DefWindowProcW(w, m, a, b) }
            }
            // Medidas en píxeles reales, como la app.
            let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = sync_mpsc::channel();
            let flag = stop.clone();
            let thread = thread::spawn(move || unsafe {
                timeBeginPeriod(1);
                let class = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    lpszClassName: w!("ParlandaPrueba"),
                    ..Default::default()
                };
                RegisterClassW(&class);
                let window = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    class.lpszClassName,
                    w!("Prueba de Parlanda"),
                    WS_POPUP,
                    0,
                    0,
                    width,
                    height,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                tx.send(window.0 as isize).unwrap();
                let screen = GetDC(Some(window));
                let back = CreateCompatibleDC(Some(screen));
                let bitmap = CreateCompatibleBitmap(screen, width, height);
                SelectObject(back, bitmap.into());
                let noise: Vec<u32> = (0..512 * 512u32).map(|i| 0x404040 + (i.wrapping_mul(0x9E3779B1) >> 7 & 0x3F3F3F)).collect();
                let mut header = BITMAPINFO::default();
                header.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
                (header.bmiHeader.biWidth, header.bmiHeader.biHeight) = (512, 512);
                (header.bmiHeader.biPlanes, header.bmiHeader.biBitCount) = (1, 32);
                let mut painted = 0;
                while !flag.load(Relaxed) {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                    let fill = |r: RECT, color: u32| {
                        let brush = CreateSolidBrush(COLORREF(color));
                        FillRect(back, &r, brush);
                        let _ = DeleteObject(brush.into());
                    };
                    let time = clock_ms();
                    fill(RECT { left: 0, top: 0, right: width, bottom: height }, 0x00804020);
                    for i in 0..24 {
                        let x = (time as i32 / 2 + i * 97) % width;
                        let y = height / 4 + i * height / 40;
                        let color = 0x00FFFFFF & (i as u32).wrapping_mul(0x9E3779B1);
                        fill(RECT { left: x, top: y, right: x + 60, bottom: y + 30 }, color);
                    }
                    if noisy {
                        let (x, y) = (painted % 150, painted / 2 % 300);
                        let (top, pixels) = (height / 8, noise.as_ptr().cast());
                        StretchDIBits(back, 0, top, width, height - top, x, y, 360, 200, Some(pixels), &header, DIB_RGB_COLORS, SRCCOPY);
                    }
                    let cell = width / 16;
                    for bit in 0..16 {
                        let color = if time >> bit & 1 == 1 { 0x00FFFFFF } else { 0 };
                        let left = bit * cell;
                        fill(RECT { left, top: 0, right: left + cell, bottom: height / 8 }, color);
                    }
                    let _ = BitBlt(screen, 0, 0, width, height, Some(back), 0, 0, SRCCOPY);
                    let _ = GdiFlush();
                    painted += 1;
                    thread::sleep(Duration::from_millis(3));
                }
                let _ = DestroyWindow(window);
                painted
            });
            Self { window: rx.recv().unwrap(), size: (width as u32, height as u32), stop, thread: Some(thread) }
        }
    }

    impl Drop for Clock {
        fn drop(&mut self) {
            self.stop.store(true, Relaxed);
            let _ = self.thread.take().unwrap().join();
        }
    }

    /// Lee la hora pintada en la imagen que recibió quien mira.
    struct Reader {
        gpu: Gpu,
        opened: Vec<(SharedId, ID3D11Texture2D)>,
        copy: ID3D11Texture2D,
        size: Size,
        part: Size,
    }

    impl Reader {
        fn new(size: Size, part: Size) -> Self {
            let gpu = Gpu::for_video().unwrap();
            Self { copy: Self::row(&gpu, size), gpu, opened: Vec::new(), size, part }
        }

        /// Un par de filas de la imagen que se pueden leer desde la CPU.
        fn row(gpu: &Gpu, size: Size) -> ID3D11Texture2D {
            let description = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: 2,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut copy = None;
            unsafe { gpu.device.CreateTexture2D(&description, None, Some(&mut copy)).unwrap() };
            copy.unwrap()
        }

        fn time(&mut self, screen: &Screen) -> Option<u32> {
            let (id, _) = screen.picture.lock().unwrap().filter(|(_, size)| *size == self.size)?;
            let copy = self.copy.clone();
            self.copy(id, &copy)?;
            self.read(&copy)
        }

        fn copy(&mut self, id: SharedId, row: &ID3D11Texture2D) -> Option<()> {
            if self.opened.iter().all(|(known, _)| *known != id) {
                self.opened.push((id, id.open(&self.gpu.device).ok()?));
            }
            let (_, texture) = self.opened.iter().find(|(known, _)| *known == id)?;
            let y = self.part.1 / 16;
            let part = D3D11_BOX { left: 0, top: y, front: 0, right: self.size.0, bottom: y + 2, back: 1 };
            unsafe { self.gpu.context.CopySubresourceRegion(row, 0, 0, 0, 0, texture, 0, Some(&part)) };
            Some(())
        }

        /// La hora que hay en una fila ya copiada. Espera a la GPU si hace falta.
        fn read(&self, row: &ID3D11Texture2D) -> Option<u32> {
            unsafe {
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                self.gpu.context.Map(row, 0, D3D11_MAP_READ, 0, Some(&mut map)).ok()?;
                let pixels = std::slice::from_raw_parts(map.pData.cast::<u32>(), self.size.0 as usize);
                let cell = self.part.0 as usize / 16;
                let bit = |i: usize| ((pixels[i * cell + cell / 2] >> 8 & 0xFF) > 127) as u32;
                let time = (0..16).map(|i| bit(i) << i).sum();
                self.gpu.context.Unmap(row, 0);
                Some(time)
            }
        }
    }

    async fn pair(net: Net) -> (Arc<Room>, Arc<Room>) {
        let code = crate::code::generate();
        let quiet = || -> crate::net::Notify { Arc::new(|| {}) };
        let ana = Room::create(Kind::Room, "", code.clone(), "Ana", net.clone(), quiet()).await.unwrap();
        while ana.entry() != crate::net::Entry::Open {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let beto = Room::join(code, "Beto", net, quiet()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        (ana, beto)
    }

    fn percentile(values: &mut [f32], p: f32) -> f32 {
        values.sort_by(f32::total_cmp);
        values.get(((values.len() as f32 - 1.0) * p) as usize).copied().unwrap_or(f32::NAN)
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Show {
        Window,
        Monitor,
    }

    /// Transmite la ventana de prueba, sola o dentro de la pantalla completa, y mide lo que ve
    /// la otra persona durante `seconds`.
    async fn watch_clock_on(clock: &Clock, net: Net, show: Show, height: Option<u32>, seconds: u64) -> (f32, f32) {
        watch_limited(clock, net, show, height, seconds, 0).await
    }

    async fn watch_limited(
        clock: &Clock,
        net: Net,
        show: Show,
        height: Option<u32>,
        seconds: u64,
        kbps: u32,
    ) -> (f32, f32) {
        let source = match show {
            Show::Window => Source::Window(clock.window),
            Show::Monitor => crate::capture::targets()[0].source,
        };
        let (ana, beto) = pair(net).await;
        beto.video.limit_kbps.store(kbps, Relaxed);
        let broadcast = Broadcast::start(ana.clone(), source, height, Sound::Off, false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while beto.members().iter().all(|m| m.sharing.is_none()) {
            assert!(Instant::now() < deadline, "no empezó: {:?}", broadcast.failure());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        eprintln!("red sin video: {:?}", ana.members()[0].link);
        let started = Instant::now();
        let watching = Watching::start(beto.clone(), ana.id().into());
        let screen = watching.screen.clone();
        while screen.picture.lock().unwrap().is_none() {
            assert!(Instant::now() < deadline, "no llegó imagen: {:?}", broadcast.failure());
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let first = started.elapsed();
        let (_, seen) = screen.picture.lock().unwrap().unwrap();
        // Qué parte de lo transmitido ocupa la ventana de prueba, que está en la esquina.
        let part = match show {
            Show::Window => seen,
            Show::Monitor => unsafe {
                let full = (GetSystemMetrics(SM_CXSCREEN) as u32, GetSystemMetrics(SM_CYSCREEN) as u32);
                (clock.size.0 * seen.0 / full.0, clock.size.1 * seen.1 / full.1)
            },
        };
        let (meter, speaker) = (screen.clone(), ana.clone());
        let mut delays = tokio::task::spawn_blocking(move || {
            unsafe { timeBeginPeriod(1) };
            let mut reader = Reader::new(seen, part);
            thread::sleep(Duration::from_secs(1));
            let (mut delays, mut last, mut line, mut backwards) = (Vec::new(), 0, String::new(), 0);
            let end = Instant::now() + Duration::from_secs(seconds);
            let (mut second, mut turn) = (Vec::new(), Instant::now());
            while Instant::now() < end {
                if turn.elapsed() >= Duration::from_secs(1) {
                    turn = Instant::now();
                    let kbps = meter.meter.kbps.load(Relaxed);
                    // Ida y vuelta de la red: lo que esperaría la voz, que viaja por el mismo camino.
                    let link = speaker.members()[0].link;
                    line += &format!(" {}/{:.0}ms/{kbps}k/{link:?}", second.len(), percentile(&mut second, 0.5));
                    second.clear();
                }
                if let Some(time) = reader.time(&meter).filter(|t| *t != last) {
                    backwards += (!delays.is_empty() && (time.wrapping_sub(last) & 0xFFFF) > 0x8000) as u32;
                    last = time;
                    delays.push((clock_ms().wrapping_sub(time) & 0xFFFF) as f32);
                    second.push(*delays.last().unwrap());
                }
                thread::sleep(Duration::from_millis(1));
            }
            eprintln!("cada segundo (FPS/retraso/kbps/red):{line}; {backwards} hacia atrás");
            assert_eq!(backwards, 0, "muestra imágenes viejas");
            delays
        })
        .await
        .unwrap();
        let lags = watching.screen.lags.lock().unwrap().clone();
        let fps = delays.len() as f32 / seconds as f32;
        let median = percentile(&mut delays, 0.5);
        eprintln!(
            "{show:?} -> {seen:?}: primera imagen {first:?}, {fps:.1} imágenes distintas/s, retraso {median:.0} ms (99 %: {:.0}), \
             codificar+red+decodificar {:.1} ms, {} kbps, {} FPS enviados",
            percentile(&mut delays, 0.99),
            percentile(&mut lags.clone(), 0.5),
            watching.screen.meter.kbps.load(Relaxed),
            broadcast.screen.meter.fps.load(Relaxed),
        );
        assert_eq!(broadcast.viewers(), 1);
        tokio::task::spawn_blocking(move || {
            drop(watching);
            // Sin nadie mirando, a los dos segundos deja de capturar.
            thread::sleep(Duration::from_millis(2600));
            assert_eq!((broadcast.viewers(), broadcast.screen.meter.fps.load(Relaxed)), (0, 0));
            drop(broadcast);
        })
        .await
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while beto.members().iter().any(|m| m.sharing.is_some()) {
            assert!(Instant::now() < deadline, "sigue figurando que transmite");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        ana.leave().await;
        beto.leave().await;
        (fps, median)
    }

    /// `cargo test gpu_ -- --ignored --nocapture --test-threads 1`. Muestra ventanas unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_stream_end_to_end() {
        let clock = Clock::open(1280, 720, false);
        for (show, old, height) in [
            (Show::Window, false, None),
            (Show::Monitor, false, None),
            (Show::Monitor, false, Some(1080)),
            (Show::Monitor, true, Some(1080)),
        ] {
            crate::capture::tests::LIKE_WINDOWS_10.store(old, Relaxed);
            eprint!("{} ", if old { "[Windows 10]" } else { "[Windows 11]" });
            let (fps, delay) = watch_clock_on(&clock, Net::Local(MemoryLookup::new()), show, height, 3).await;
            assert!(fps > 57.0 && delay < 80.0, "{fps} FPS, {delay} ms");
        }
        crate::capture::tests::LIKE_WINDOWS_10.store(false, Relaxed);
    }

    /// Sin conexión directa todo pasa por el relay público, que limita la velocidad: la calidad
    /// tiene que bajar sola, sin que se acumule retraso.
    /// Verse uno mismo no depende de que haya alguien mirando, ni codifica para nadie.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_own_preview() {
        let clock = Clock::open(1280, 720, false);
        let (ana, beto) = pair(Net::Local(MemoryLookup::new())).await;
        let broadcast = Broadcast::start(ana.clone(), Source::Window(clock.window), None, Sound::Off, false);
        let screen = broadcast.screen.clone();
        // Como la ventana: avisa que la muestra y lee cada imagen nueva.
        let look = |seconds: u64| {
            let screen = screen.clone();
            tokio::task::spawn_blocking(move || {
                unsafe { timeBeginPeriod(1) };
                let deadline = Instant::now() + Duration::from_secs(5);
                let (_, size) = loop {
                    screen.saw();
                    if let Some(picture) = *screen.picture.lock().unwrap() {
                        break picture;
                    }
                    assert!(Instant::now() < deadline, "no apareció");
                    thread::sleep(Duration::from_millis(5));
                };
                let mut reader = Reader::new(size, size);
                let (mut delays, mut last) = (Vec::new(), 0);
                let end = Instant::now() + Duration::from_secs(seconds);
                while Instant::now() < end {
                    screen.saw();
                    if let Some(time) = reader.time(&screen).filter(|t| *t != last) {
                        last = time;
                        delays.push((clock_ms().wrapping_sub(time) & 0xFFFF) as f32);
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                (delays.len() as f32 / seconds as f32, percentile(&mut delays, 0.5))
            })
        };
        look(3).await.unwrap();
        let (fps, delay) = look(4).await.unwrap();
        let sent = broadcast.screen.meter.fps.load(Relaxed);
        eprintln!("a solas: {fps:.1} imágenes/s, retraso {delay:.0} ms, {sent} FPS codificados");
        assert!(fps > 55.0 && delay < 60.0);
        assert_eq!(sent, 0, "codifica para nadie");

        let watching = Watching::start(beto.clone(), ana.id().into());
        let (fps, _) = look(4).await.unwrap();
        let (sent, got) = (broadcast.screen.meter.fps.load(Relaxed), watching.screen.meter.fps.load(Relaxed));
        eprintln!("con alguien mirando: {fps:.1} imágenes/s propias, {sent} FPS enviados, {got} recibidos");
        assert!(fps > 55.0 && sent >= 58 && got >= 58);

        // Oculta, se suelta la imagen; los demás siguen viendo.
        tokio::time::sleep(Duration::from_millis(5500)).await;
        assert!(screen.picture.lock().unwrap().is_none());
        assert!(watching.screen.meter.fps.load(Relaxed) >= 58);
        look(1).await.unwrap(); // Y se puede volver a mostrar.
        tokio::task::spawn_blocking(move || drop((watching, broadcast))).await.unwrap();
        ana.leave().await;
        beto.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_stream_over_the_relay() {
        let clock = Clock::open(1280, 720, true);
        watch_clock_on(&clock, Net::OnlyRelay, Show::Window, None, 14).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_stream_on_a_slow_link() {
        let clock = Clock::open(1280, 720, true);
        watch_clock_on(&clock, Net::Local(MemoryLookup::new()), Show::Window, None, 4).await;
        let net = Net::Local(MemoryLookup::new());
        let (fps, delay) = watch_limited(&clock, net, Show::Window, None, 14, 2500).await;
        assert!(fps > 50.0 && delay < 200.0, "{fps} FPS, {delay} ms");
    }

    /// Con muy poca conexión achica la imagen, y los FPS siguen.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_stream_shrinks_on_a_very_slow_link() {
        let clock = Clock::open(1600, 900, true);
        let (ana, beto) = pair(Net::Local(MemoryLookup::new())).await;
        beto.video.limit_kbps.store(1200, Relaxed);
        let broadcast = Broadcast::start(ana.clone(), Source::Window(clock.window), None, Sound::Off, false);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let watching = Watching::start(beto.clone(), ana.id().into());
        let mut line = String::new();
        let mut last = ((0, 0), 0);
        for _ in 0..16 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let size = watching.screen.picture.lock().unwrap().map_or((0, 0), |(_, size)| size);
            last = (size, watching.screen.meter.fps.load(Relaxed));
            line += &format!(" {}p/{}", size.1, last.1);
        }
        eprintln!("cada segundo (alto/FPS):{line}");
        tokio::task::spawn_blocking(move || drop((watching, broadcast))).await.unwrap();
        assert!(last.0.1 < 900 && last.1 >= 50, "{last:?}");
        ana.leave().await;
        beto.leave().await;
    }

    /// Con dos mirando, el de la mala conexión recibe otra versión y el otro no se entera.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_a_slow_viewer_does_not_touch_the_rest() {
        let clock = Clock::open(1920, 1080, true);
        let net = Net::Local(MemoryLookup::new());
        let (ana, beto) = pair(net.clone()).await;
        let carla = Room::join(ana.code.clone(), "Carla", net, Arc::new(|| {})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        carla.video.limit_kbps.store(1500, Relaxed);
        let broadcast = Broadcast::start(ana.clone(), Source::Window(clock.window), None, Sound::Off, false);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let watching = [&beto, &carla].map(|room| Watching::start(room.clone(), ana.id().into()));
        let (mut seen, before) = ([const { Vec::new() }; 2], cpu());
        for _ in 0..18 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            for (seen, watching) in seen.iter_mut().zip(&watching) {
                let height = watching.screen.picture.lock().unwrap().map_or(0, |(_, size)| size.1);
                seen.push((height, watching.screen.meter.fps.load(Relaxed)));
            }
        }
        let light = broadcast.screen.light.load(Relaxed);
        eprintln!("buena conexión: {:?}\nmala: {:?}", seen[0], seen[1]);
        eprintln!("en la liviana: {light}; {:.2} núcleos entre los tres", (cpu() - before) / 18.0);
        tokio::task::spawn_blocking(move || drop((watching, broadcast))).await.unwrap();
        // Al abrir la otra, un cuadro puede salir una décima tarde, pero no se pierde ninguno.
        assert!(seen[0][2..].windows(2).all(|two| two[0].0 == 1080 && two[0].1 + two[1].1 >= 114));
        assert!(light == 1 && seen[1][17].0 < 1080 && seen[1][17].1 >= 50);
        for room in [ana, beto, carla] {
            room.leave().await;
        }
    }

    /// Hace de juego sin límite de FPS: a pantalla completa, al frente y con toda la GPU, desde otro
    /// proceso. Estar al frente importa: es a quien Windows le da la GPU primero.
    #[test]
    #[ignore]
    fn fake_game() {
        use windows::{
            Win32::{
                Graphics::{
                    Direct3D::Fxc::D3DCompile,
                    Dxgi::{Common::*, *},
                },
                System::Threading::{AttachThreadInput, GetCurrentThreadId},
            },
            core::{Interface, s},
        };
        let Ok(seconds) = std::env::var("FAKE_GAME_SECONDS") else { return };
        let gpu = Gpu::for_window().unwrap();
        let source = "RWTexture2D<float4> o : register(u0);
            [numthreads(8, 8, 1)] void main(uint3 p : SV_DispatchThreadID) {
                float4 v = float4(p.xy, 1, 2);
                for (int i = 0; i < 90; i++) v = sin(v * 1.31 + v.yzwx);
                o[p.xy] = v;
            }";
        unsafe {
            let mut blob = None;
            D3DCompile(source.as_ptr().cast(), source.len(), None, None, None, s!("main"), s!("cs_5_0"), 0, 0, &mut blob, None)
                .unwrap();
            let blob = blob.unwrap();
            let code = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let mut shader = None;
            gpu.device.CreateComputeShader(code, None, Some(&mut shader)).unwrap();
            let format = DXGI_FORMAT_R16G16B16A16_FLOAT;
            let target =
                gpu.texture((2560, 1440), format, D3D11_BIND_UNORDERED_ACCESS, D3D11_RESOURCE_MISC_FLAG(0)).unwrap();
            let mut view = None;
            gpu.device.CreateUnorderedAccessView(&target, None, Some(&mut view)).unwrap();
            gpu.context.CSSetShader(&shader.unwrap(), None);
            gpu.context.CSSetUnorderedAccessViews(0, 1, Some(&view), None);
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let style = WS_POPUP | WS_VISIBLE;
            let name = w!("Juego de prueba");
            let window =
                CreateWindowExW(WS_EX_TOPMOST, w!("STATIC"), name, style, 0, 0, w, h, None, None, None, None).unwrap();
            // Windows no deja pasar al frente a cualquiera; sí a quien comparte el teclado con el de adelante.
            let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let _ = AttachThreadInput(front, GetCurrentThreadId(), true);
            let _ = SetForegroundWindow(window);
            let _ = AttachThreadInput(front, GetCurrentThreadId(), false);
            assert_eq!(GetForegroundWindow(), window, "el juego no quedó al frente");
            let description = DXGI_SWAP_CHAIN_DESC1 {
                Width: 2560,
                Height: 1440,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32,
                ..Default::default()
            };
            let adapter = gpu.device.cast::<IDXGIDevice>().unwrap().GetAdapter().unwrap();
            let factory: IDXGIFactory2 = adapter.GetParent().unwrap();
            let swap_chain = factory.CreateSwapChainForHwnd(&gpu.device, window, &description, None, None).unwrap();
            // Dos cuadros en camino, como un juego.
            let mut underway: VecDeque<Mark> = VecDeque::new();
            let (mut frames, end) = (0usize, Instant::now() + Duration::from_secs(seconds.parse().unwrap()));
            let started = Instant::now();
            while Instant::now() < end {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                while underway.len() == 2 {
                    if underway[0].reached(1) {
                        underway.pop_front();
                    }
                }
                for _ in 0..10 {
                    gpu.context.Dispatch(2560 / 8, 1440 / 8, 1);
                }
                let back: ID3D11Texture2D = swap_chain.GetBuffer(0).unwrap();
                gpu.context.CopyResource(&back, &target);
                underway.push_back(gpu.mark(D3D11_CONTEXT_TYPE_ALL).unwrap());
                swap_chain.Present(0, DXGI_PRESENT_ALLOW_TEARING).unwrap();
                frames += 1;
            }
            eprintln!("JUEGO {:.1}", frames as f32 / started.elapsed().as_secs_f32());
        }
    }

    fn start_fake_game(seconds: u32) -> std::process::Child {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "stream::tests::fake_game", "--nocapture"])
            .env("FAKE_GAME_SECONDS", seconds.to_string())
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    fn game_fps(game: std::process::Child) -> f32 {
        let output = game.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        text.split("JUEGO ").nth(1).and_then(|t| t.trim().parse().ok()).unwrap_or_else(|| panic!("{text}"))
    }

    /// Quien transmite y quien mira con un juego al frente: el video sigue fluido y con su calidad.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_watching_beside_a_game() {
        crate::guard::raise_priority();
        let clock = Clock::open(1920, 1080, true);
        let (ana, beto) = pair(Net::Local(MemoryLookup::new())).await;
        let broadcast = Broadcast::start(ana.clone(), Source::Window(clock.window), None, Sound::Off, false);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let watching = Watching::start(beto.clone(), ana.id().into());
        let game = start_fake_game(8);
        tokio::time::sleep(Duration::from_secs(3)).await;
        // Se copia la hora de cada imagen que se ofrece a la ventana y se leen todas al final:
        // leerlas en el momento también esperaría al juego.
        let screen = watching.screen.clone();
        let look = move || {
            unsafe { timeBeginPeriod(1) };
            let size = screen.picture.lock().unwrap().unwrap().1;
            let mut reader = Reader::new(size, size);
            let (mut last, mut rows) = (None, Vec::new());
            let (mut sent, mut copied) = (None::<Mark>, 0);
            let end = Instant::now() + Duration::from_secs(4);
            while Instant::now() < end {
                let picture = *screen.picture.lock().unwrap();
                if let Some((id, _)) = picture.filter(|_| picture != last) {
                    let row = Reader::row(&reader.gpu, size);
                    reader.copy(id, &row).unwrap();
                    rows.push(row);
                    last = picture;
                }
                // Como en la app, lo que se junta mientras hay un envío en camino sale en el próximo.
                let busy = sent.as_ref().is_some_and(|mark| !mark.reached(0));
                if !busy && rows.len() > copied {
                    sent = Some(reader.gpu.mark(D3D11_CONTEXT_TYPE_ALL).unwrap());
                    copied = rows.len();
                }
                thread::sleep(Duration::from_millis(1));
            }
            let mut times: Vec<_> = rows.iter().map(|row| reader.read(row).unwrap()).collect();
            let backwards = times.windows(2).filter(|t| (t[1].wrapping_sub(t[0]) & 0xFFFF) > 0x8000).count();
            times.dedup();
            (rows.len() / 4, times.len() / 4, backwards, size)
        };
        let (shown, different, backwards, size) = tokio::task::spawn_blocking(look).await.unwrap();
        let (sent, kbps) = (broadcast.screen.meter.fps.load(Relaxed), watching.screen.meter.kbps.load(Relaxed));
        let game = tokio::task::spawn_blocking(|| game_fps(game)).await.unwrap();
        eprintln!(
            "juego: {game:.1} FPS; enviados {sent} FPS, {kbps} kbps; para mostrar {shown} de {size:?}, \
             {different} distintas, {backwards} hacia atrás"
        );
        assert!(sent >= 58 && shown >= 50 && kbps > 6000 && size == (1920, 1080));
        assert!(different >= 38 && backwards == 0);
        tokio::task::spawn_blocking(move || drop((watching, broadcast))).await.unwrap();
        ana.leave().await;
        beto.leave().await;
    }

    /// Con la GPU al 100 % por otro proceso: ni la transmisión se traba ni el juego lo nota.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_stream_beside_a_game() {
        let game = || tokio::task::spawn_blocking(|| game_fps(start_fake_game(4)));
        let clock = Clock::open(1920, 1080, false);
        let before = game().await.unwrap();
        let (ana, beto) = pair(Net::Local(MemoryLookup::new())).await;
        let broadcast = Broadcast::start(ana.clone(), Source::Window(clock.window), None, Sound::Off, false);
        // Alguien mira sin decodificar, que es el costo real de quien transmite.
        let (sink, mut packets) = mpsc::channel(4);
        beto.video.watching.lock().unwrap().insert(ana.id(), Watched { sink, volume: 1.0 });
        tokio::time::sleep(Duration::from_millis(500)).await;
        beto.ask_to_watch(ana.id().into(), true);
        tokio::spawn(async move { while packets.recv().await.is_some() {} });
        let during = game().await.unwrap();
        let sent = broadcast.screen.meter.fps.load(Relaxed);
        eprintln!("juego: {before:.1} FPS, {during:.1} transmitiendo; enviados {sent} FPS");
        assert!(sent >= 58 && during > before * 0.92);

        // Viéndose uno mismo, con la ventana dibujando la imagen desde su propio dispositivo.
        let (screen, stop) = (broadcast.screen.clone(), Arc::new(AtomicBool::new(false)));
        let (done, clock_size) = (stop.clone(), clock.size);
        let window = thread::spawn(move || {
            let gpu = Gpu::for_window().unwrap();
            let (bind, misc) = (D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG(0));
            let copy = gpu.texture(clock_size, DXGI_FORMAT_B8G8R8A8_UNORM, bind, misc).unwrap();
            let (mut opened, mut drawn): (Vec<(SharedId, ID3D11Texture2D)>, u32) = (Vec::new(), 0);
            while !done.load(Relaxed) {
                screen.saw();
                let picture = *screen.picture.lock().unwrap();
                if let Some((id, _)) = picture {
                    if opened.iter().all(|(known, _)| *known != id) {
                        opened.push((id, id.open(&gpu.device).unwrap()));
                    }
                    let (_, texture) = opened.iter().find(|(known, _)| *known == id).unwrap();
                    unsafe {
                        gpu.context.CopyResource(&copy, texture);
                        gpu.context.Flush();
                    }
                    drawn += 1;
                }
                thread::sleep(TICK);
            }
            drawn
        });
        let watching_self = game().await.unwrap();
        let sent = broadcast.screen.meter.fps.load(Relaxed);
        stop.store(true, Relaxed);
        let drawn = window.join().unwrap();
        eprintln!("con vista previa: juego {watching_self:.1} FPS; enviados {sent} FPS; dibujó {drawn} veces");
        assert!(sent >= 58 && watching_self > before * 0.92 && drawn > 100);
        tokio::task::spawn_blocking(move || drop(broadcast)).await.unwrap();
        watch_clock_on(&clock, Net::Local(MemoryLookup::new()), Show::Window, None, 3).await;
        ana.leave().await;
        beto.leave().await;
    }
}
