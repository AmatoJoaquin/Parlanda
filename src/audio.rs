//! Voz: micrófono → limpieza (eco, ruido, nivel) → Opus → red, y la vuelta mezclada al altavoz.
//! También el sonido de las transmisiones, en estéreo. Todo a 48 kHz; Windows convierte desde y
//! hacia el formato real del dispositivo.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use iroh::EndpointId;
use opus::{Application, Bitrate, Channels, Decoder, Encoder, Signal, SoftClip};
use sonora::{
    AudioProcessing, Config, StreamConfig,
    config::{AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression},
};
use wasapi::{AudioClient, DeviceEnumerator, DeviceState, Direction, SampleType, SessionState, StreamMode, WaveFormat};
use windows::{
    Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            AvSetMmThreadCharacteristicsW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    },
    core::{PWSTR, w},
};

use crate::net::Room;

const RATE: u32 = 48_000;
/// 10 ms: lo que procesa la limpieza de voz de una vez.
const BLOCK: usize = 480;
/// 20 ms: lo que lleva cada paquete.
const FRAME: usize = 2 * BLOCK;
/// Lo mismo en estéreo, con los dos canales intercalados.
const STEREO: usize = 2 * FRAME;

/// Opus emite paquetes de 1 o 2 bytes cuando no hay voz; esos no se envían.
const SILENT_PACKET: usize = 2;
/// Durante el silencio llega un paquete suelto de vez en cuando: hablar son varios seguidos.
const TALKING: u32 = 3;

/// Ordena los paquetes de una persona y absorbe la irregularidad de la red.
pub struct Jitter {
    decoder: Decoder,
    channels: usize,
    packets: BTreeMap<u32, Vec<u8>>,
    next: Option<u32>,
    waited: usize,
    /// Tramas de espera antes de empezar a sonar. Crece si llegan tarde y baja si va bien.
    delay: usize,
    on_time: u32,
    missing: u32,
    run: u32,
}

const MIN_DELAY: usize = 2;
const MAX_DELAY: usize = 10;
/// Tramas perdidas seguidas que se rellenan antes de darse por terminado.
const MAX_MISSING: u32 = 3;

impl Jitter {
    pub fn new(channels: Channels) -> Self {
        Self {
            decoder: Decoder::new(RATE, channels).expect("parámetros de Opus válidos"),
            channels: channels as usize,
            packets: BTreeMap::new(),
            next: None,
            waited: 0,
            delay: MIN_DELAY + 1,
            on_time: 0,
            missing: 0,
            run: 0,
        }
    }

    pub fn push(&mut self, seq: u32, opus: &[u8]) {
        if self.next.is_some_and(|next| seq < next) {
            self.delay = (self.delay + 1).min(MAX_DELAY);
            self.on_time = 0;
            return;
        }
        self.packets.insert(seq, opus.to_vec());
        // Nadie legítimo acumula más de un segundo.
        while self.packets.len() > 50 {
            self.packets.pop_first();
        }
    }

    pub fn is_talking(&self) -> bool {
        self.run >= TALKING
    }

    #[cfg(test)]
    pub fn buffered(&self) -> usize {
        self.packets.len()
    }

    /// Entrega los próximos 20 ms, o `false` si no hay nada que sonar.
    fn pull(&mut self, out: &mut [f32]) -> bool {
        debug_assert_eq!(out.len(), FRAME * self.channels);
        let seq = match self.next {
            Some(seq) => seq,
            None => {
                let Some((&first, _)) = self.packets.first_key_value() else { return false };
                self.waited += 1;
                match self.packets.keys().nth(1) {
                    // Con alguien callado, Opus manda cada 420 ms un paquete suelto con ruido de
                    // fondo, que sonaba como un "ts": no se empieza hasta que lo siga otro.
                    None => return false,
                    Some(second) if second - first > MAX_MISSING => {
                        self.packets.pop_first();
                        self.waited = 1;
                        return false;
                    }
                    Some(_) if self.waited < self.delay => return false,
                    Some(_) => first,
                }
            }
        };
        self.waited = 0;

        let decoded = if let Some(packet) = self.packets.remove(&seq) {
            self.missing = 0;
            self.run += 1;
            self.decoder.decode_float(&packet, out, false)
        } else {
            self.missing += 1;
            if self.missing > MAX_MISSING {
                // Dejó de hablar, o el corte es largo: se vuelve a empezar con lo que llegue.
                self.next = None;
                self.missing = 0;
                self.run = 0;
                return false;
            }
            match self.packets.get(&(seq + 1)) {
                // El paquete siguiente trae una copia reducida del perdido.
                Some(following) => self.decoder.decode_float(following, out, true),
                None => self.decoder.decode_float(&[], out, false),
            }
        };
        self.next = Some(seq.wrapping_add(1));

        self.on_time += 1;
        if self.on_time > 500 {
            self.on_time = 0;
            self.delay = (self.delay - 1).max(MIN_DELAY);
        }
        // Los relojes de dos equipos no van iguales: si se acumula retraso, se salta una trama.
        if self.packets.len() > self.delay + 4 {
            self.next = self.packets.pop_first().map(|(seq, _)| seq + 1);
        }
        decoded.is_ok_and(|samples| samples == FRAME)
    }
}

type Cleaner = Arc<Mutex<AudioProcessing>>;

fn cleaner() -> Cleaner {
    let config = Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: Some(EchoCanceller::default()),
        noise_suppression: Some(NoiseSuppression::default()),
        gain_controller2: Some(GainController2 {
            adaptive_digital: Some(AdaptiveDigital::default()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mono = StreamConfig::new(RATE, 1);
    let apm = AudioProcessing::builder()
        .config(config)
        .capture_config(mono)
        .render_config(mono)
        .build();
    Arc::new(Mutex::new(apm))
}

/// Lo más bajo que se mide. Con el umbral acá, el micrófono está siempre abierto.
pub const SILENCE: i32 = -60;
/// Tramas que sigue abierto al soltar la tecla o al bajar la voz, para no cortar el final.
const KEY_TAIL: u32 = 8;
const VOICE_TAIL: u32 = 15;

/// Cuándo se abre el micrófono. Lo comparten la ventana, las teclas y el hilo de audio.
pub struct Mic {
    /// Solo se habla con la tecla apretada.
    pub by_key: AtomicBool,
    pub talk: AtomicBool,
    /// Susurrar también tiene tecla: sin apretarla se habla con todos.
    pub whisper_by_key: AtomicBool,
    pub whisper: AtomicBool,
    /// Se está escribiendo en la ventana.
    pub writing: AtomicBool,
    /// En dB.
    pub threshold: AtomicI32,
    /// Lo que capta en este momento, en dB.
    pub level: AtomicI32,
}

impl Default for Mic {
    fn default() -> Self {
        Self {
            by_key: false.into(),
            talk: false.into(),
            whisper_by_key: false.into(),
            whisper: false.into(),
            writing: false.into(),
            threshold: SILENCE.into(),
            level: SILENCE.into(),
        }
    }
}

/// A quiénes les llega la voz, o `None` si es a toda la sala.
pub type Audience = Option<BTreeSet<EndpointId>>;

/// Decide, trama a trama, si se envía lo que capta el micrófono y a quién.
#[derive(Default)]
struct Gate {
    tail: u32,
    audience: Audience,
    audience_tail: u32,
}

impl Gate {
    fn is_open(&mut self, mic: &Mic, muted: bool, whisper: Audience, level: i32) -> bool {
        // El final de un susurro tampoco lo oye el resto.
        match whisper {
            Some(_) => (self.audience, self.audience_tail) = (whisper, KEY_TAIL),
            None if self.audience_tail > 0 => self.audience_tail -= 1,
            None => self.audience = None,
        }
        let by_key = mic.by_key.load(Relaxed);
        let whisper_key = mic.whisper.load(Relaxed) && self.audience.is_some();
        let wanted = if by_key || whisper_key {
            mic.talk.load(Relaxed) || whisper_key
        } else {
            level >= mic.threshold.load(Relaxed)
        };
        if muted {
            self.tail = 0;
            return false;
        }
        if wanted {
            self.tail = if by_key || whisper_key { KEY_TAIL } else { VOICE_TAIL };
        } else if self.tail > 0 {
            self.tail -= 1;
            return true;
        }
        wanted
    }
}

fn decibels(samples: &[f32]) -> i32 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    ((10.0 * power.log10()) as i32).clamp(SILENCE, 0)
}

struct Uplink {
    cleaner: Cleaner,
    encoder: Encoder,
    pending: Vec<f32>,
    /// La trama anterior, si no se envió: ahí puede estar el comienzo de la palabra.
    before: Option<Vec<f32>>,
    gate: Gate,
    /// Quiénes recibieron lo último.
    sent_to: Audience,
    seq: u32,
    run: u32,
}

impl Uplink {
    fn new(cleaner: Cleaner) -> Result<Self> {
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(48_000))?;
        encoder.set_signal(Signal::Voice)?;
        encoder.set_dtx(true)?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(10)?;
        let pending = Vec::with_capacity(FRAME);
        Ok(Self { cleaner, encoder, pending, before: None, gate: Gate::default(), sent_to: None, seq: 0, run: 0 })
    }

    fn is_talking(&self) -> bool {
        self.run >= TALKING
    }

    fn push(
        &mut self,
        block: &[f32],
        mic: &Mic,
        muted: bool,
        whisper: Audience,
        mut send: impl FnMut(u32, &[u8], &Audience),
    ) -> Result<()> {
        let mut clean = [0.0; BLOCK];
        // En silencio también se procesa, para no perder el modelo del eco.
        self.cleaner
            .lock()
            .unwrap()
            .process_capture_f32(&[block], &mut [&mut clean])
            .map_err(|e| anyhow::anyhow!("limpieza de voz: {e:?}"))?;
        self.pending.extend_from_slice(&clean);
        if self.pending.len() < FRAME {
            return Ok(());
        }
        // El número avanza aunque no se envíe: es la línea de tiempo del que escucha.
        self.seq = self.seq.wrapping_add(1);
        let frame = std::mem::replace(&mut self.pending, Vec::with_capacity(FRAME));
        let level = decibels(&frame);
        mic.level.store(level, Relaxed);
        if !self.gate.is_open(mic, muted, whisper, level) {
            self.run = 0;
            self.before = (!muted).then_some(frame);
            return Ok(());
        }
        if self.gate.audience != self.sent_to {
            // Cada paquete trae una copia de respaldo del anterior, que era para otros.
            self.encoder.reset_state()?;
            self.sent_to = self.gate.audience.clone();
        }
        let first = self.before.take().map(|frame| (self.seq.wrapping_sub(1), frame));
        for (seq, frame) in first.into_iter().chain([(self.seq, frame)]) {
            let mut packet = [0; 1000];
            let len = self.encoder.encode_float(&frame, &mut packet)?;
            if len > SILENT_PACKET {
                self.run += 1;
                send(seq, &packet[..len], &self.sent_to);
            } else {
                self.run = 0;
            }
        }
        Ok(())
    }
}

/// Lo que avisa cada sonido.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cue {
    Joined,
    Left,
    Muted,
    Unmuted,
    /// Alguien levantó la mano.
    Hand,
}

/// Avisos cortos que se mezclan con las voces: salen por la misma salida y no vuelven como eco.
#[derive(Default)]
pub struct Chimes {
    pub off: AtomicBool,
    playing: Mutex<Option<(Cue, usize, Instant)>>,
}

impl Chimes {
    /// Largo de cada nota: 110 ms.
    const NOTE: usize = 5280;

    pub fn play(&self, cue: Cue) {
        let mut playing = self.playing.lock().unwrap();
        // Al entrar aparecen todos juntos: alcanza con un aviso.
        let repeated = playing.is_some_and(|(last, _, since)| last == cue && since.elapsed() < Duration::from_secs(2));
        if !self.off.load(Relaxed) && !repeated {
            *playing = Some((cue, 0, Instant::now()));
        }
    }

    fn add_to(&self, out: &mut [f32; STEREO]) {
        let mut playing = self.playing.lock().unwrap();
        let Some((cue, at, _)) = playing.as_mut() else { return };
        let notes: &[f32] = match cue {
            Cue::Joined => &[523.0, 784.0],
            Cue::Left => &[784.0, 523.0],
            Cue::Muted => &[330.0],
            Cue::Unmuted => &[660.0],
            Cue::Hand => &[880.0, 880.0],
        };
        for pair in out.chunks_exact_mut(2) {
            let Some(note) = notes.get(*at / Self::NOTE) else { return };
            let step = (*at % Self::NOTE) as f32;
            // Sube y baja suave, para que no haga clic.
            let shape = (std::f32::consts::PI * step / Self::NOTE as f32).sin().powi(2);
            let sample = 0.14 * shape * (std::f32::consts::TAU * note * step / RATE as f32).sin();
            pair.iter_mut().for_each(|s| *s += sample);
            *at += 1;
        }
    }
}

/// Un micrófono o una salida de sonido.
#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
}

pub fn devices(direction: Direction) -> Vec<Device> {
    let list = || -> Result<Vec<Device>> {
        let found = DeviceEnumerator::new()?.get_device_collection(direction)?;
        let device = |d: wasapi::Device| Some(Device { id: d.get_id().ok()?, name: d.get_friendlyname().ok()? });
        Ok(found.into_iter().flatten().filter_map(device).collect())
    };
    list().unwrap_or_else(|e| {
        eprintln!("[audio] no se pudo listar los dispositivos: {e:#}");
        Vec::new()
    })
}

/// De dónde sale el sonido de una transmisión.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sound {
    Off,
    /// Todo lo que suena en el equipo menos esta app: nadie se oye a sí mismo de vuelta.
    All,
    /// Un programa, por su número de proceso.
    App(u32),
}

/// Programas que tienen abierto el sonido: proceso y nombre.
pub fn apps() -> Vec<(u32, String)> {
    let mut apps: Vec<(u32, String)> = Vec::new();
    let mut list = || -> Result<()> {
        let outputs = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
        for device in outputs.into_iter().flatten() {
            let sessions = device.get_iaudiosessionmanager()?.get_audiosessionenumerator()?;
            for session in sessions.into_iter().flatten() {
                let Ok(process) = session.get_process_id() else { continue };
                if process == 0
                    || process == std::process::id()
                    || matches!(session.get_state(), Ok(SessionState::Expired))
                {
                    continue;
                }
                if let Some(name) = process_name(process).filter(|n| apps.iter().all(|(_, other)| other != n)) {
                    apps.push((process, name));
                }
            }
        }
        Ok(())
    };
    if let Err(e) = list() {
        eprintln!("[audio] no se pudo listar los programas: {e:#}");
    }
    apps.sort_by_key(|(_, name)| name.to_lowercase());
    apps
}

fn process_name(process: u32) -> Option<String> {
    let (mut path, mut length) = ([0u16; 1024], 1024);
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut length);
        let _ = CloseHandle(handle);
        result.ok()?;
    }
    let path = String::from_utf16_lossy(&path[..length as usize]);
    Some(std::path::Path::new(&path).file_stem()?.to_string_lossy().into_owned())
}

/// Un sentido del audio en su propio hilo; se detiene al soltarlo.
struct Worker {
    line: Arc<Line>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Line {
    stop: AtomicBool,
    failed: AtomicBool,
    /// Dispositivo elegido, o `None` para seguir al predeterminado de Windows.
    device: Mutex<Option<String>>,
    /// Eligieron otro: hay que volver a abrir.
    changed: AtomicBool,
}

impl Worker {
    /// Mantiene vivo `run`: si el dispositivo falla o se desconecta, reintenta.
    fn start(
        name: &str,
        room: Arc<Room>,
        device: Option<String>,
        run: impl Fn(&Room, &Line, &dyn Fn()) -> Result<()> + Send + 'static,
    ) -> Self {
        let line = Arc::new(Line { device: Mutex::new(device), ..Default::default() });
        let shared = line.clone();
        let body = move || {
            let line = shared;
            let _ = wasapi::initialize_mta().ok();
            // El planificador multimedia de Windows atiende este hilo antes que a los juegos.
            let mut task = 0;
            if let Err(e) = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) } {
                eprintln!("[audio] sin prioridad multimedia: {e}");
            }
            let report = |failed: bool| {
                if line.failed.swap(failed, Relaxed) != failed {
                    room.changed();
                }
            };
            while !line.stop.load(Relaxed) {
                if let Err(e) = run(&room, &line, &|| report(false)) {
                    eprintln!("[audio] {}: {e:#}", thread::current().name().unwrap_or_default());
                    report(true);
                    thread::sleep(Duration::from_millis(500));
                }
            }
        };
        let thread = thread::Builder::new().name(name.into()).spawn(body).expect("crear hilo de audio");
        Self { line, thread: Some(thread) }
    }

    fn failed(&self) -> bool {
        self.line.failed.load(Relaxed)
    }

    fn choose(&self, device: Option<String>) {
        *self.line.device.lock().unwrap() = device;
        self.line.changed.store(true, Relaxed);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.line.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Micrófono y salida de una sala.
pub struct Audio {
    mic: Worker,
    speaker: Worker,
}

impl Audio {
    pub fn start(room: Arc<Room>, mic: Option<String>, speaker: Option<String>) -> Self {
        let cleaner = cleaner();
        let echo = cleaner.clone();
        Self {
            mic: Worker::start("voz-entrada", room.clone(), mic, move |room, line, ok| {
                capture(room, &cleaner, line, ok)
            }),
            speaker: Worker::start("voz-salida", room, speaker, move |room, line, ok| {
                playback(room, &echo, line, ok)
            }),
        }
    }

    pub fn choose_mic(&self, device: Option<String>) {
        self.mic.choose(device);
    }

    pub fn choose_speaker(&self, device: Option<String>) {
        self.speaker.choose(device);
    }

    pub fn mic_failed(&self) -> bool {
        self.mic.failed()
    }

    pub fn speaker_failed(&self) -> bool {
        self.speaker.failed()
    }
}

/// El sonido de mi transmisión; se deja de enviar al soltarlo.
pub struct StreamSound(Worker);

impl StreamSound {
    pub fn start(room: Arc<Room>, sound: Sound) -> Option<Self> {
        let (process, only_it) = match sound {
            Sound::Off => return None,
            Sound::All => (std::process::id(), false),
            Sound::App(process) => (process, true),
        };
        Some(Self(Worker::start("sonido", room, None, move |room, line, ok| {
            share_sound(room, process, only_it, line, ok)
        })))
    }

    pub fn failed(&self) -> bool {
        self.0.failed()
    }
}

/// Un dispositivo abierto.
struct Stream {
    client: AudioClient,
    event: wasapi::Handle,
    /// El elegido, si no estaba y se usa el predeterminado en su lugar.
    missing: Option<String>,
    checked: Instant,
}

impl Stream {
    fn open(direction: Direction, channels: usize, buffer_ms: i64, line: &Line) -> Result<Self> {
        line.changed.store(false, Relaxed);
        let wanted = line.device.lock().unwrap().clone();
        let (client, missing) = match wanted.as_deref().map(connected) {
            Some(Some(device)) => (device.get_iaudioclient()?, None),
            // Este cliente sigue al dispositivo predeterminado si el usuario lo cambia.
            _ => (AudioClient::new_default_device_client(direction)?, wanted),
        };
        Self::start(client, direction, channels, buffer_ms, missing)
    }

    fn start(
        mut client: AudioClient,
        direction: Direction,
        channels: usize,
        buffer_ms: i64,
        missing: Option<String>,
    ) -> Result<Self> {
        let format = WaveFormat::new(32, 32, SampleType::Float, RATE as usize, channels, None);
        let mode = StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: buffer_ms * 10_000 };
        client.initialize_client(&format, direction, mode, None)?;
        let event = client.set_get_eventhandle()?;
        Ok(Self { client, event, missing, checked: Instant::now() })
    }

    /// Espera al dispositivo. `Ok(false)` si hay que terminar o volver a abrir.
    fn tick(&mut self, line: &Line) -> Result<bool> {
        if let Some(wanted) = &self.missing
            && self.checked.elapsed() > Duration::from_secs(3)
        {
            self.checked = Instant::now();
            if connected(wanted).is_some() {
                return Ok(false); // Volvieron a enchufar el elegido.
            }
        }
        for _ in 0..10 {
            if line.stop.load(Relaxed) || line.changed.load(Relaxed) {
                return Ok(false);
            }
            if self.event.wait_for_event(200).is_ok() {
                return Ok(true);
            }
        }
        bail!("el dispositivo dejó de responder")
    }
}

fn connected(id: &str) -> Option<wasapi::Device> {
    let device = DeviceEnumerator::new().ok()?.get_device(id).ok()?;
    matches!(device.get_state(), Ok(DeviceState::Active)).then_some(device)
}

/// Saca de `bytes` un bloque completo de muestras, si lo hay.
fn take_block(bytes: &mut VecDeque<u8>, block: &mut [f32]) -> bool {
    if bytes.len() < block.len() * 4 {
        return false;
    }
    for sample in block {
        *sample = f32::from_le_bytes(std::array::from_fn(|_| bytes.pop_front().unwrap_or(0)));
    }
    true
}

fn capture(room: &Room, cleaner: &Cleaner, line: &Line, ok: &dyn Fn()) -> Result<()> {
    let mut stream = Stream::open(Direction::Capture, 1, 40, line).context("abrir micrófono")?;
    let device = stream.client.get_audiocaptureclient()?;
    let mut uplink = Uplink::new(cleaner.clone())?;
    let mut bytes = VecDeque::new();
    let mut block = [0.0; BLOCK];
    stream.client.start_stream()?;
    while stream.tick(line)? {
        while device.get_next_packet_size()?.unwrap_or(0) > 0 {
            device.read_from_device_to_deque(&mut bytes)?;
        }
        while take_block(&mut bytes, &mut block) {
            let muted = room.muted.load(Relaxed) || room.is_silenced();
            uplink.push(&block, &room.mic, muted, room.whispering_to(), |seq, opus, to| room.send_voice(seq, opus, to))?;
            if room.speaking.swap(uplink.is_talking(), Relaxed) != uplink.is_talking() {
                room.changed();
            }
        }
        ok();
    }
    stream.client.stop_stream()?;
    Ok(())
}

fn playback(room: &Room, cleaner: &Cleaner, line: &Line, ok: &dyn Fn()) -> Result<()> {
    let mut stream = Stream::open(Direction::Render, 2, 20, line).context("abrir altavoz")?;
    let device = stream.client.get_audiorenderclient()?;
    let mut clip = SoftClip::new(Channels::Stereo);
    let mut queue: VecDeque<u8> = VecDeque::new();
    stream.client.start_stream()?;
    while stream.tick(line)? {
        let frames = stream.client.get_available_space_in_frames()? as usize;
        while queue.len() < frames * 8 {
            let mixed = mix(room, &mut clip);
            // Lo que va a sonar es lo que habrá que restar del micrófono, que es mono.
            let mono: [f32; FRAME] = std::array::from_fn(|i| (mixed[2 * i] + mixed[2 * i + 1]) / 2.0);
            let mut cleaner = cleaner.lock().unwrap();
            for block in mono.chunks_exact(BLOCK) {
                let _ = cleaner.process_render_f32(&[block], &mut [&mut [0.0; BLOCK]]);
            }
            drop(cleaner);
            queue.extend(mixed.iter().flat_map(|s| s.to_le_bytes()));
        }
        device.write_to_device_from_deque(frames, &mut queue, None)?;
        ok();
    }
    stream.client.stop_stream()?;
    Ok(())
}

fn sound_encoder() -> Result<Encoder> {
    let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::Audio)?;
    encoder.set_bitrate(Bitrate::Bits(128_000))?;
    Ok(encoder)
}

/// Captura lo que suena y lo envía a quienes miran. Si no mira nadie, no captura.
fn share_sound(room: &Room, process: u32, only_it: bool, line: &Line, ok: &dyn Fn()) -> Result<()> {
    if room.video.viewers() == 0 {
        thread::sleep(Duration::from_millis(50));
        return Ok(());
    }
    let client = AudioClient::new_application_loopback_client(process, only_it)
        .context("este Windows no permite capturar el sonido de los programas")?;
    let stream = Stream::start(client, Direction::Capture, 2, 40, None).context("capturar el sonido")?;
    let device = stream.client.get_audiocaptureclient()?;
    let mut encoder = sound_encoder()?;
    let mut bytes = VecDeque::new();
    let (mut frame, mut packet) = ([0.0; STEREO], [0; 1000]);
    let (mut seq, mut quiet) = (0u32, 0);
    stream.client.start_stream()?;
    ok();
    while !line.stop.load(Relaxed) && room.video.viewers() > 0 {
        // Sin nada sonando puede no haber avisos: no es una falla.
        if stream.event.wait_for_event(200).is_err() {
            continue;
        }
        while device.get_next_packet_size()?.unwrap_or(0) > 0 {
            device.read_from_device_to_deque(&mut bytes)?;
        }
        while take_block(&mut bytes, &mut frame) {
            seq = seq.wrapping_add(1);
            quiet = if frame.iter().all(|s| s.abs() < 1e-5) { quiet + 1 } else { 0 };
            if quiet < 10 {
                let length = encoder.encode_float(&frame, &mut packet)?;
                room.send_sound(seq, &packet[..length]);
            }
        }
    }
    stream.client.stop_stream()?;
    Ok(())
}

/// Amplificación para un volumen de 0 a 200 %. El oído percibe en escala logarítmica, y el
/// cuadrado se le parece bastante: 200 % son 12 dB más.
pub fn gain(percent: f32) -> f32 {
    (percent / 100.0).powi(2)
}

/// Las voces al centro y las transmisiones que se están mirando en estéreo.
fn mix(room: &Room, clip: &mut SoftClip) -> [f32; STEREO] {
    let mut out = [0.0; STEREO];
    let (mut voice, mut sound) = ([0.0; FRAME], [0.0; STEREO]);
    let deafened = room.deafened.load(Relaxed);
    for peer in room.peers() {
        let (sounds, talking) = {
            let mut jitter = peer.voice.lock().unwrap();
            (jitter.pull(&mut voice), jitter.is_talking())
        };
        if sounds && !deafened {
            let gain = room.gain(&peer);
            out.iter_mut().zip(voice.iter().flat_map(|v| [v, v])).for_each(|(o, v)| *o += v * gain);
        }
        if peer.speaking.swap(talking, Relaxed) != talking {
            room.changed();
        }
        if let Some(volume) = room.video.volume(peer.id)
            && peer.sound.lock().unwrap().pull(&mut sound)
            && !deafened
        {
            out.iter_mut().zip(&sound).for_each(|(o, s)| *o += s * volume);
        }
    }
    room.chimes.add_to(&mut out);
    clip.apply(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    /// Algo con el ritmo de la voz: armónicos de 140 Hz modulados a 4 sílabas por segundo.
    fn babble(n: usize) -> f32 {
        let t = n as f32 / RATE as f32;
        let tau = std::f32::consts::TAU;
        let syllable = (tau * 2.0 * t).sin().powi(2);
        let tone: f32 = (1..12).map(|h| (tau * 140.0 * h as f32 * t).sin() / h as f32).sum();
        0.2 * syllable * tone
    }

    fn encoded(frames: usize) -> Vec<Vec<u8>> {
        let mut encoder = Uplink::new(cleaner()).unwrap().encoder;
        (0..frames)
            .map(|f| {
                let pcm: Vec<f32> = (0..FRAME).map(|i| babble(f * FRAME + i)).collect();
                encoder.encode_vec_float(&pcm, 1000).unwrap()
            })
            .collect()
    }

    #[test]
    fn voice_survives_loss_and_reordering() {
        let packets = encoded(200);
        let mut jitter = Jitter::new(Channels::Mono);
        let mut out = [0.0; FRAME];
        let mut heard = Vec::new();
        for (i, pair) in packets.chunks(2).enumerate() {
            let seq = 1 + 2 * i as u32;
            // Llegan de a dos y al revés, y falta uno de cada veinte.
            for (offset, packet) in pair.iter().enumerate().rev() {
                if (seq + offset as u32) % 20 != 0 {
                    jitter.push(seq + offset as u32, packet);
                }
            }
            for _ in 0..2 {
                if jitter.pull(&mut out) {
                    heard.extend_from_slice(&out);
                }
            }
        }
        let frames = heard.len() / FRAME;
        assert!(frames >= 190, "solo sonaron {frames} de 200 tramas");
        let original: Vec<f32> = (0..heard.len()).map(babble).collect();
        let ratio = rms(&heard) / rms(&original);
        assert!((0.7..1.3).contains(&ratio), "el volumen cambió x{ratio}");
        assert!(jitter.is_talking());
    }

    #[test]
    fn stream_sound_keeps_left_and_right_apart() {
        let mut encoder = sound_encoder().unwrap();
        let mut jitter = Jitter::new(Channels::Stereo);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for f in 0..100 {
            let pcm: Vec<f32> = (0..FRAME).flat_map(|i| [babble(f * FRAME + i), 0.0]).collect();
            jitter.push(f as u32, &encoder.encode_vec_float(&pcm, 1000).unwrap());
            let mut out = [0.0; STEREO];
            if jitter.pull(&mut out) {
                left.extend(out.iter().step_by(2));
                right.extend(out.iter().skip(1).step_by(2));
            }
        }
        assert!(left.len() >= 95 * FRAME);
        assert!(rms(&left) > 0.02 && rms(&right) < rms(&left) / 30.0, "{} {}", rms(&left), rms(&right));
    }

    #[test]
    fn silence_stops_and_speech_resumes() {
        let packets = encoded(20);
        let mut jitter = Jitter::new(Channels::Mono);
        let mut out = [0.0; FRAME];
        packets.iter().take(10).zip(1..).for_each(|(p, seq)| jitter.push(seq, p));
        let first = (0..50).filter(|_| jitter.pull(&mut out)).count();
        assert!((8..=13).contains(&first), "{first}");
        assert!(!jitter.is_talking());
        // Vuelve a hablar mucho después, como hace Opus al salir del silencio.
        packets.iter().skip(10).zip(5000..).for_each(|(p, seq)| jitter.push(seq, p));
        assert!((0..50).filter(|_| jitter.pull(&mut out)).count() >= 8);
    }

    #[test]
    fn a_backlog_does_not_become_permanent_delay() {
        let packets = encoded(50);
        let mut jitter = Jitter::new(Channels::Mono);
        let mut out = [0.0; FRAME];
        packets.iter().take(30).zip(1..).for_each(|(p, seq)| jitter.push(seq, p));
        for (p, seq) in packets.iter().skip(30).zip(31..) {
            jitter.pull(&mut out);
            jitter.push(seq, p);
        }
        assert!(jitter.packets.len() < 15, "quedaron {} tramas", jitter.packets.len());
    }

    #[test]
    fn silence_is_not_transmitted_and_mute_sends_nothing() {
        let mut uplink = Uplink::new(cleaner()).unwrap();
        let mic = Mic::default();
        let mut sent = 0;
        for _ in 0..300 {
            uplink.push(&[0.0; BLOCK], &mic, false, None, |_, _, _| sent += 1).unwrap();
        }
        assert!(sent < 25, "{sent} paquetes de 150 en silencio");
        assert!(!uplink.is_talking());
        for b in 0..200 {
            let block: Vec<f32> = (0..BLOCK).map(|i| babble(b * BLOCK + i)).collect();
            uplink.push(&block, &mic, true, None, |_, _, _| panic!("silenciado y transmitiendo")).unwrap();
        }
    }

    /// Con alguien callado, Opus manda cada 420 ms un paquete suelto con el ruido de su pieza.
    #[test]
    fn a_quiet_microphone_does_not_tick() {
        let (mut uplink, mic) = (Uplink::new(cleaner()).unwrap(), Mic::default());
        let mut jitter = Jitter::new(Channels::Mono);
        let (mut seed, mut in_silence) = (1u32, 0);
        let mut heard = Vec::new();
        // Habla 4 s, se calla 6 s y vuelve a hablar 1 s.
        for b in 0..1100 {
            let talks = !(400..1000).contains(&b);
            let block: Vec<f32> = (0..BLOCK)
                .map(|i| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let room = 0.003 * (seed as f32 / u32::MAX as f32 - 0.5);
                    room + if talks { babble(b * BLOCK + i) } else { 0.0 }
                })
                .collect();
            uplink
                .push(&block, &mic, false, None, |seq, opus, _| {
                    in_silence += (500..1000).contains(&b) as u32;
                    jitter.push(seq, opus);
                })
                .unwrap();
            if b % 2 == 1 {
                heard.push(jitter.pull(&mut [0.0; FRAME]));
            }
        }
        assert!((5..50).contains(&in_silence), "la prueba no mide nada: {in_silence} paquetes");
        let ticks = heard[250..500].iter().filter(|h| **h).count();
        assert_eq!(ticks, 0, "tramas que sonaron con el otro callado");
        let back = heard[500..].iter().filter(|h| **h).count();
        assert!(back >= 45, "al volver a hablar solo sonaron {back} de 50 tramas");
    }

    fn someone() -> Audience {
        Some([iroh::SecretKey::generate().public()].into())
    }

    #[test]
    fn the_microphone_opens_by_key_or_by_volume() {
        let (mut gate, mic) = (Gate::default(), Mic::default());
        assert!(gate.is_open(&mic, false, None, SILENCE), "de entrada, siempre abierto");
        assert!(!gate.is_open(&mic, true, None, 0), "silenciado no se abre nunca");

        mic.threshold.store(-30, Relaxed);
        assert!(!gate.is_open(&mic, false, None, -31));
        assert!(gate.is_open(&mic, false, None, -30));
        let open = (0..100).take_while(|_| gate.is_open(&mic, false, None, -50)).count();
        assert_eq!(open as u32, VOICE_TAIL, "no corta el final de la palabra");

        mic.by_key.store(true, Relaxed);
        assert!(!gate.is_open(&mic, false, None, 0), "sin la tecla no se oye nada");
        mic.talk.store(true, Relaxed);
        assert!(gate.is_open(&mic, false, None, -50) && !gate.is_open(&mic, true, None, 0));

        // La tecla de susurrar sola también abre, pero no si no hay a quién.
        mic.talk.store(false, Relaxed);
        mic.whisper.store(true, Relaxed);
        assert!(!gate.is_open(&mic, false, None, 0));
        let beto = someone();
        assert!(gate.is_open(&mic, false, beto.clone(), -50));
        mic.whisper.store(false, Relaxed);
        while gate.is_open(&mic, false, None, -50) {
            assert_eq!(gate.audience, beto, "el final del susurro se oyó en la sala");
        }
        assert_eq!(gate.audience, None);
    }

    #[test]
    fn the_start_of_a_word_is_kept() {
        let (mut uplink, mic) = (Uplink::new(cleaner()).unwrap(), Mic::default());
        mic.by_key.store(true, Relaxed);
        let mut sent = Vec::new();
        for b in 0..60 {
            mic.talk.store(b >= 41, Relaxed);
            let block: Vec<f32> = (0..BLOCK).map(|i| babble(b * BLOCK + i)).collect();
            uplink.push(&block, &mic, false, None, |seq, _, _| sent.push(seq)).unwrap();
        }
        assert_eq!(sent, (20..=30).collect::<Vec<_>>(), "la tecla se apretó en la trama 21");
    }

    /// Los paquetes llevan una copia del anterior por si se pierde: no puede ser la de un susurro.
    #[test]
    fn a_whisper_does_not_leak_into_the_next_packet() {
        let (mut uplink, mic) = (Uplink::new(cleaner()).unwrap(), Mic::default());
        let beto = someone();
        let copy = |packet: &[u8]| {
            let mut out = [0.0; FRAME];
            Decoder::new(RATE, Channels::Mono).unwrap().decode_float(packet, &mut out, true).unwrap();
            rms(&out)
        };
        // Se alterna muchas veces: no todos los paquetes traen copia.
        let (mut first, mut later, mut was_whisper) = (Vec::new(), Vec::new(), false);
        for b in 0..2000 {
            let block: Vec<f32> = (0..BLOCK).map(|i| babble(b * BLOCK + i)).collect();
            let to = if b / 50 % 2 == 0 { beto.clone() } else { None };
            uplink
                .push(&block, &mic, false, to, |_, opus, to| {
                    if to.is_none() {
                        if was_whisper { &mut first } else { &mut later }.push(copy(opus));
                    }
                    was_whisper = to.is_some();
                })
                .unwrap();
        }
        // Sin copia, el decodificador deja un ruido de fondo de 0,0008.
        assert!(first.len() >= 19 && later.iter().filter(|c| **c > 0.01).count() > 50, "la prueba no mide nada");
        assert!(first.iter().all(|c| *c < 1e-3), "se oyó el susurro: {first:?}");
    }

    #[test]
    fn chimes_are_short_and_not_repeated() {
        let chimes = Chimes::default();
        let listen = || {
            let blocks = (0..50).map(|_| {
                let mut out = [0.0; STEREO];
                chimes.add_to(&mut out);
                rms(&out)
            });
            blocks.filter(|level| *level > 1e-3).count()
        };
        assert_eq!(listen(), 0);
        chimes.play(Cue::Joined);
        assert!((9..=12).contains(&listen()), "dos notas de 110 ms");
        chimes.play(Cue::Joined);
        assert_eq!(listen(), 0, "varios que entran juntos suenan una vez");
        chimes.play(Cue::Muted);
        assert!((4..=6).contains(&listen()));
        chimes.off.store(true, Relaxed);
        chimes.play(Cue::Unmuted);
        assert_eq!(listen(), 0);
    }

    #[test]
    fn echo_from_the_speakers_is_removed() {
        let cleaner = cleaner();
        let delay = 60 * 48; // 60 ms entre altavoz y micrófono
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for b in 0..800 {
            let far: Vec<f32> = (0..BLOCK).map(|i| babble(b * BLOCK + i)).collect();
            let echo: Vec<f32> = (0..BLOCK)
                .map(|i| (b * BLOCK + i).checked_sub(delay).map_or(0.0, |n| 0.5 * babble(n)))
                .collect();
            let mut out = [0.0; BLOCK];
            let mut apm = cleaner.lock().unwrap();
            apm.process_render_f32(&[&far], &mut [&mut [0.0; BLOCK]]).unwrap();
            apm.process_capture_f32(&[&echo], &mut [&mut out]).unwrap();
            if b >= 500 {
                before.extend(echo);
                after.extend(out);
            }
        }
        let db = 20.0 * (rms(&after) / rms(&before)).log10();
        assert!(db < -20.0, "el eco solo bajó {db:.1} dB");
    }

    /// Usa el micrófono y el altavoz del equipo, casi en silencio:
    /// `cargo test real_devices -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_devices_keep_real_time() {
        use std::sync::atomic::AtomicUsize;
        let net = crate::net::Net::Public;
        let room = Room::create(crate::net::Kind::Room, "", "0000000000".to_owned(), "", net, Arc::new(|| {}));
        let room = room.await.unwrap();
        let (ticks, line) = (Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]), Arc::new(Line::default()));
        let output = devices(Direction::Render).pop().expect("sin salida de sonido");
        assert!(!devices(Direction::Capture).is_empty());
        let chosen = ["{0.0.1.00000000}.{desenchufado}".to_owned(), output.id];
        let cleaner = cleaner();
        let threads: Vec<_> = (0..2)
            .map(|side| {
                let (room, ticks, stop, cleaner) = (room.clone(), ticks.clone(), line.clone(), cleaner.clone());
                let device = chosen[side].clone();
                thread::spawn(move || {
                    let _ = wasapi::initialize_mta().ok();
                    let line = Line { device: Mutex::new(Some(device)), ..Default::default() };
                    let count = || {
                        ticks[side].fetch_add(1, Relaxed);
                        line.stop.store(stop.stop.load(Relaxed), Relaxed);
                    };
                    match side {
                        0 => capture(&room, &cleaner, &line, &count),
                        _ => playback(&room, &cleaner, &line, &count),
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_secs(3)).await;
        line.stop.store(true, Relaxed);
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        // Windows avisa cada 10 ms: unas 300 veces en 3 s.
        let [mic, speaker] = std::array::from_fn(|i| ticks[i].load(Relaxed));
        eprintln!("avisos en 3 s: micrófono {mic}, altavoz {speaker}");
        assert!(mic > 250 && speaker > 250);
        room.leave().await;
    }

    /// Dos notas casi inaudibles, una por canal, desde otro proceso. Lo lanza la prueba.
    #[test]
    #[ignore]
    fn fake_app_with_sound() {
        let Ok(notes) = std::env::var("FAKE_SOUND") else { return };
        let notes: Vec<f32> = notes.split(',').map(|n| n.parse().unwrap()).collect();
        wasapi::initialize_mta().ok().unwrap();
        let line = Line::default();
        let mut stream = Stream::open(Direction::Render, 2, 40, &line).unwrap();
        let device = stream.client.get_audiorenderclient().unwrap();
        let (mut n, mut queue, end) = (0u32, VecDeque::new(), Instant::now() + Duration::from_secs(12));
        stream.client.start_stream().unwrap();
        while Instant::now() < end && stream.tick(&line).unwrap() {
            let frames = stream.client.get_available_space_in_frames().unwrap() as usize;
            for _ in 0..frames {
                for note in &notes {
                    let wave = (n as f32 * note * std::f32::consts::TAU / RATE as f32).sin() * 0.003;
                    queue.extend(wave.to_le_bytes());
                }
                n += 1;
            }
            device.write_to_device_from_deque(frames, &mut queue, None).unwrap();
        }
    }

    /// Cuánto hay de una nota en `samples`.
    fn level(samples: &[f32], note: f32) -> f32 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, s) in samples.iter().enumerate() {
            let phase = i as f32 * note * std::f32::consts::TAU / RATE as f32;
            re += s * phase.cos();
            im += s * phase.sin();
        }
        2.0 * (re * re + im * im).sqrt() / samples.len() as f32
    }

    /// `cargo test real_stream_sound -- --ignored --nocapture`. Suena muy bajo unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_stream_sound() {
        use crate::net::{Entry, Kind, Net};
        use std::process::{Command, Stdio};
        let test = std::env::current_exe().unwrap();
        let args = "--ignored --exact audio::tests::fake_app_with_sound";
        // Un programa hijo de este cuenta como parte de la app; el otro, lanzado por WMI, no.
        let mut one = Command::new(&test)
            .args(args.split(' '))
            .env("FAKE_SOUND", "500,900")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let script = format!(
            "$s = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{{ShowWindow=[uint16]0}}; \
             Invoke-CimMethod Win32_Process Create -Arguments @{{ProcessStartupInformation=$s; \
             CommandLine='cmd /c \"set FAKE_SOUND=1300,1300&& \"{}\" {args}\"'}}",
            test.display()
        );
        let started = Command::new("powershell").args(["-NoProfile", "-Command", &script]).stdout(Stdio::null()).status();
        assert!(started.unwrap().success());
        let code = crate::code::generate();
        let net = Net::Local(iroh::address_lookup::memory::MemoryLookup::new());
        let quiet = || -> crate::net::Notify { Arc::new(|| {}) };
        let ana = Room::create(Kind::Room, "", code.clone(), "Ana", net.clone(), quiet()).await.unwrap();
        while ana.entry() != Entry::Open {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let beto = Room::join(code, "Beto", net, quiet()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(apps().iter().any(|(_, name)| name.starts_with("parlanda-")), "{:?}", apps());
        let mut watching = crate::stream::Watching::start(beto.clone(), ana.id().into());
        for (sound, volume) in [(Sound::App(one.id()), 1.0), (Sound::App(one.id()), 0.7), (Sound::All, 1.0)] {
            watching.volume = volume;
            watching.apply_volume();
            let (room, listener) = (ana.clone(), beto.clone());
            let (left, right) = tokio::task::spawn_blocking(move || {
                let sharing = StreamSound::start(room, sound).unwrap();
                thread::sleep(Duration::from_millis(500));
                *listener.peers()[0].sound.lock().unwrap() = Jitter::new(Channels::Stereo);
                let mut clip = SoftClip::new(Channels::Stereo);
                let (mut left, mut right, start) = (Vec::new(), Vec::new(), Instant::now());
                for turn in 1..=100 {
                    let out = mix(&listener, &mut clip);
                    if out.iter().any(|s| *s != 0.0) {
                        left.extend(out.iter().step_by(2).copied());
                        right.extend(out.iter().skip(1).step_by(2).copied());
                    }
                    thread::sleep((start + Duration::from_millis(20 * turn)).saturating_duration_since(Instant::now()));
                }
                assert!(!sharing.failed());
                (left, right)
            })
            .await
            .unwrap();
            let [a, b, c, d] = [level(&left, 500.0), level(&left, 900.0), level(&right, 500.0), level(&right, 900.0)];
            let extra = level(&left, 1300.0);
            eprintln!("{sound:?} volumen {volume}: {} ms oídos; izq {a:.4} {b:.4}, der {c:.4} {d:.4}, otro programa {extra:.4}", left.len() / 48);
            assert!(left.len() >= 90 * FRAME, "se cortó");
            if sound == Sound::All {
                assert!(extra > 0.0015 && a < 0.001 && d < 0.001, "tiene que oírse todo menos lo propio");
            } else {
                let expected = 0.003 * volume * volume;
                assert!((a / expected - 1.0).abs() < 0.2 && (d / expected - 1.0).abs() < 0.2, "volumen {a} {d}");
                assert!(b < a / 10.0 && c < d / 10.0, "canales mezclados");
                assert!(extra < 0.0002, "se coló otro programa");
            }
        }
        tokio::task::spawn_blocking(move || drop(watching)).await.unwrap();
        let _ = one.kill();
        let _ = one.wait();
        ana.leave().await;
        beto.leave().await;
    }
}
