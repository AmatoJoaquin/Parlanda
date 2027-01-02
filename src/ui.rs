//! Pantallas. Sin animaciones: solo se dibuja cuando algo cambia.

use std::{
    collections::{BTreeMap, HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};

use egui::{
    Align, Align2, Button, CentralPanel, Color32, ComboBox, CornerRadius, FontData, FontDefinitions, FontFamily,
    FontId, Frame, Key, Label, Layout, Margin, Panel, Response, RichText, ScrollArea, Sense, Slider, Stroke,
    TextEdit, TextStyle, TextureHandle, TextureId, TextureOptions, Ui, Vec2, WidgetInfo, WidgetType, vec2,
};

use crate::{
    audio::{Audio, Device, SILENCE, Sound, apps, devices, gain},
    board::Surface,
    camera::cameras,
    capture::{Source, Target, process_of, targets},
    code,
    config::{Config, Memberships, save_room, take_room},
    gpu::{SharedId, Size},
    firewall, firma,
    group::{MAIN, Membership, Scope},
    guard::{self, Return},
    install,
    keys::{Combo, Hotkeys, Keys, Recorder},
    links,
    net::{
        End, Entry, Fail, Kind, Link, MAX_CHAT, MAX_NAME, Member, Net, Notify, Room, Seen, download,
        look_group,
    },
    photo::{self, Photo},
    stream::{self, Broadcast, Feed, MAX_STREAMS, Meter, Watching, bitrate_for, output_size},
    update::{Offer, dots},
};
use iroh::EndpointId;
use wasapi::Direction;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

#[path = "ui_group.rs"]
mod group;
use group::{Glances, MAIN_NAME, Manage, badge};
#[path = "ui_board.rs"]
mod board;
use board::{Pen, Sheet, blank, paint};
#[path = "ui_cards.rs"]
mod cards;
use cards::{Card, SMOKE, backdrop, card, glass, reflection, shine, stage};

/// Textura y tamaño de cada video que se está mirando.
pub type Pictures = HashMap<Feed, (TextureId, Size)>;

const BACK: Color32 = Color32::from_rgb(0x17, 0x18, 0x1B);
/// Vidrio: más o menos luz sobre lo que haya detrás.
const SIDE: Color32 = light(0x0E);
const RAISED: Color32 = light(0x16);
const HOVER: Color32 = light(0x24);
const PRESS: Color32 = light(0x32);
const LINE: Color32 = light(0x22);
const FIELD: Color32 = Color32::from_black_alpha(0x70);
/// Para menús y lo que va sobre una foto, donde lo de atrás no se tiene que ver.
const SOLID: Color32 = Color32::from_rgb(0x2C, 0x2F, 0x36);
/// El redondeo de paneles y tarjetas.
const ROUND: u8 = 14;
const TEXT: Color32 = Color32::from_rgb(0xEC, 0xED, 0xEE);
const WEAK: Color32 = Color32::from_rgb(0xA6, 0xAA, 0xB2);
const ACCENT: Color32 = Color32::from_rgb(0xF2, 0xB2, 0x4C);
const ACCENT_HOVER: Color32 = Color32::from_rgb(0xFF, 0xC6, 0x6B);
const ON_ACCENT: Color32 = Color32::from_rgb(0x22, 0x18, 0x06);
const LIVE: Color32 = Color32::from_rgb(0x58, 0xCF, 0x8B);
const DANGER: Color32 = Color32::from_rgb(0xF4, 0x7C, 0x78);
const DANGER_BACK: Color32 = Color32::from_rgb(0x4A, 0x26, 0x28);
const ACCENT_BACK: Color32 = Color32::from_rgb(0x43, 0x32, 0x0F);
/// El carril de los controles deslizantes: 3:1 contra los paneles.
const TRACK: Color32 = Color32::from_rgb(0x7A, 0x80, 0x8C);

const fn light(amount: u8) -> Color32 {
    Color32::from_rgba_premultiplied(amount, amount, amount, amount)
}

/// Los iconos propios: están en assets/iconos, y assets/iconos.py arma con ellos la fuente.
pub mod icon {
    pub const MIC: &str = "\u{E000}";
    pub const MIC_OFF: &str = "\u{E001}";
    pub const SOUND: &str = "\u{E002}";
    pub const SOUND_OFF: &str = "\u{E003}";
    pub const COPY: &str = "\u{E004}";
    pub const DONE: &str = "\u{E005}";
    pub const REMOVE: &str = "\u{E006}";
    pub const WARNING: &str = "\u{E007}";
    pub const SCREEN: &str = "\u{E008}";
    pub const FULL: &str = "\u{E009}";
    pub const SMALL: &str = "\u{E00A}";
    pub const DOWNLOAD: &str = "\u{E00B}";
    pub const SETTINGS: &str = "\u{E00C}";
    pub const SEND: &str = "\u{E00D}";
    pub const OPEN: &str = "\u{E00E}";
    pub const SHUT: &str = "\u{E00F}";
    pub const CAMERA: &str = "\u{E010}";
    pub const VIDEO: &str = "\u{E011}";
    pub const MINIMIZE: &str = "\u{E012}";
    pub const MAXIMIZE: &str = "\u{E013}";
    pub const RESTORE: &str = "\u{E014}";
    pub const HAND: &str = "\u{E015}";
    pub const BOARD: &str = "\u{E016}";
    pub const PEN: &str = "\u{E017}";
    pub const ERASER: &str = "\u{E018}";
    pub const UNDO: &str = "\u{E019}";
    pub const TRASH: &str = "\u{E01A}";
}

pub struct App {
    runtime: tokio::runtime::Handle,
    notify: Notify,
    config: Config,
    /// Quién es este usuario en cada grupo.
    groups: Memberships,
    glances: Glances,
    code: String,
    room_name: String,
    kind: Kind,
    /// Para qué es el grupo que se está por crear.
    scope: Scope,
    /// Código del grupo guardado que se está mirando.
    selected: Option<String>,
    notice: Option<Note>,
    screen: Screen,
    devices: Devices,
    /// La ventana los pone al día antes de cada cuadro.
    pub pictures: Pictures,
    /// Texto del botón de instalar, si hay algo que instalar.
    offer: Option<&'static str>,
    /// Lo que se avisa al entrar a la sala: por qué se vuelve a ella.
    returned: Option<Note>,
    updates: Updates,
    faces: Faces,
    /// Hay que cerrar esta copia.
    pub quit: Option<Quit>,
}

/// Cámaras que se miran a la vez: cada una se descarga y se decodifica aparte.
const MAX_CAMERAS: usize = 9;

#[derive(Clone, Copy)]
pub enum Quit {
    /// Ya se abrió la copia instalada.
    Installed,
    /// La versión nueva está en su lugar: hay que volver a abrir.
    Updated,
}

/// Un aviso que se puede cerrar.
struct Note {
    glyph: &'static str,
    text: String,
}

impl From<String> for Note {
    fn from(text: String) -> Self {
        Self { glyph: icon::WARNING, text }
    }
}

impl From<Return> for Note {
    fn from(reason: Return) -> Self {
        match reason {
            Return::Crash => {
                "Parlanda tuvo un error y volvió a abrirse. Si compartías pantalla, hay que volver a compartirla."
                    .to_owned()
                    .into()
            }
            Return::Update => {
                Self { glyph: icon::DONE, text: format!("Ya tienes la versión {}.", dots(firma::current())) }
            }
        }
    }
}

/// La versión nueva que tiene un amigo, y su descarga.
struct Updates {
    runtime: tokio::runtime::Handle,
    notify: Notify,
    offer: Option<Offer>,
    getting: Option<(Arc<AtomicU32>, mpsc::Receiver<anyhow::Result<()>>)>,
    failed: Option<String>,
}

impl Updates {
    /// Devuelve `true` cuando el programa nuevo ya está en su lugar.
    fn is_ready(&mut self) -> bool {
        let Some(result) = self.getting.as_ref().and_then(|(_, result)| result.try_recv().ok()) else { return false };
        self.getting = None;
        self.failed = result.as_ref().err().map(|e| format!("{e:#}"));
        result.is_ok()
    }

    fn start(&mut self, offer: Offer) {
        let (percent, (tx, result)) = (Arc::new(AtomicU32::new(0)), mpsc::channel());
        let (notify, progress) = (self.notify.clone(), percent.clone());
        self.runtime.spawn(async move {
            let done = async {
                let file = download(Net::Public, offer, &progress, || notify()).await?;
                tokio::task::spawn_blocking(move || install::replace(&file)).await?
            };
            let _ = tx.send(done.await);
            notify();
        });
        self.getting = Some((percent, result));
        self.failed = None;
    }

    fn show(&mut self, ui: &mut Ui) {
        let Some(offer) = self.offer else { return };
        let text = match (&self.getting, &self.failed) {
            (Some((percent, _)), _) => {
                format!("Descargando la versión {}: {} %", dots(offer.version), percent.load(Relaxed))
            }
            (None, Some(e)) => format!("No se pudo actualizar: {e}."),
            _ => format!(
                "Un amigo tiene la versión {}. Al actualizar, Parlanda se cierra y vuelve a donde estabas.",
                dots(offer.version)
            ),
        };
        let button = match (&self.getting, &self.failed) {
            (Some(_), _) => None,
            (None, Some(_)) => Some("Reintentar"),
            _ => Some("Actualizar"),
        };
        let width = if button.is_some() { 110.0 } else { 0.0 };
        let action = |ui: &mut Ui| button.is_some_and(|name| primary(ui, name, true, width).clicked());
        if banner(ui, icon::DOWNLOAD, &text, width, action) {
            self.start(offer);
        }
        ui.add_space(12.0);
    }
}

/// Las fotos de perfil: la propia, y las que ya están listas para dibujarse.
struct Faces {
    notify: Notify,
    mine: Photo,
    /// Lo que elija en la ventana de Windows, mientras está abierta.
    choosing: Option<mpsc::Receiver<anyhow::Result<Option<Vec<u8>>>>>,
    /// Por persona (`None` es uno mismo) y tamaño. Se rehace si cambia la foto o la escala.
    drawn: HashMap<(Option<EndpointId>, u32), (Photo, u32, Option<TextureHandle>)>,
}

impl Faces {
    fn new(notify: Notify, mine: Photo) -> Self {
        Self { notify, mine, choosing: None, drawn: HashMap::new() }
    }

    /// La foto reducida a los píxeles justos que ocupa: ni la GPU la achica ni se ve borrosa.
    fn get(&mut self, ctx: &egui::Context, who: Option<EndpointId>, photo: &Photo, radius: f32) -> Option<TextureId> {
        if photo.is_empty() {
            return None;
        }
        let side = (radius * 2.0 * ctx.pixels_per_point()).round() as u32;
        let place = (who, radius as u32);
        if !self.drawn.get(&place).is_some_and(|(p, s, _)| Arc::ptr_eq(p, photo) && *s == side) {
            let image = photo::draw(photo, side).ok();
            let texture = image.map(|image| ctx.load_texture("foto", image, TextureOptions::LINEAR));
            self.drawn.insert(place, (photo.clone(), side, texture));
        }
        self.drawn[&place].2.as_ref().map(TextureHandle::id)
    }

    /// La propia. Al tocarla se elige una, y si ya hay, se cambia o se quita.
    fn own(&mut self, ui: &mut Ui, radius: f32, name: &str) {
        let has = !self.mine.is_empty();
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(radius * 2.0), Sense::click());
        let label = if has { "Cambiar o quitar tu foto" } else { "Elegir tu foto de perfil" };
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
        let photo = self.get(ui.ctx(), None, &self.mine.clone(), radius);
        avatar(ui.painter(), rect.center(), radius, name, photo);
        let used = response.hovered() || response.has_focus();
        let badge = rect.max - Vec2::splat(6.0);
        ui.painter().circle(badge, 8.5, if used { ACCENT } else { SOLID }, Stroke::new(2.0, BACK));
        let color = if used { ON_ACCENT } else { TEXT };
        ui.painter().text(badge, Align2::CENTER_CENTER, icon::CAMERA, FontId::proportional(9.0), color);
        let mut choose = !has && response.clicked();
        let mut remove = false;
        if has {
            egui::Popup::menu(&response).show(|ui| {
                choose = ui.button("Cambiar foto…").clicked();
                remove = ui.button("Quitar foto").clicked();
                if choose || remove {
                    ui.close(); // Con el teclado no se cierra solo.
                }
            });
        }
        response.on_hover_text(label);
        if remove {
            let _ = self.change(Vec::new());
        }
        if choose && self.choosing.is_none() {
            let (tx, result) = mpsc::channel();
            let (notify, owner) = (self.notify.clone(), unsafe { GetActiveWindow() }.0 as isize);
            std::thread::spawn(move || {
                let _ = tx.send(photo::choose(owner));
                notify();
            });
            self.choosing = Some(result);
        }
    }

    fn change(&mut self, photo: Vec<u8>) -> anyhow::Result<()> {
        self.mine = photo.into();
        photo::save(&self.mine)
    }

    /// Pone la que se eligió. Devuelve por qué no se pudo, si falló.
    fn settle(&mut self) -> Option<Note> {
        let result = match self.choosing.as_ref()?.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Ok(None),
            Ok(result) => result,
        };
        self.choosing = None;
        let e = result.and_then(|photo| photo.map_or(Ok(()), |photo| self.change(photo))).err()?;
        Some(format!("No se pudo poner la foto: {e}.").into())
    }
}

/// El permiso del Firewall de Windows, que solo se mira si alguien quedó con conexión indirecta.
enum Permit {
    Unknown,
    /// Lo tiene, o no lo quisieron dar.
    Settled,
    Missing,
    Asking(mpsc::Receiver<bool>),
    Given,
}

enum Screen {
    Home,
    Entering { label: &'static str, result: mpsc::Receiver<Result<Arc<Room>, Fail>> },
    Inside(Session),
}

struct Session {
    // Primero el audio y el video, que usan la sala.
    audio: Audio,
    hotkeys: Option<Hotkeys>,
    /// Mi pantalla y el sonido que lleva.
    broadcast: Option<(Broadcast, Sound)>,
    camera: Option<Broadcast>,
    watching: Vec<Watching>,
    room: Arc<Room>,
    /// Con quién es el chat que se ve, o `None` si es el de la sala.
    talking_to: Option<EndpointId>,
    focus_chat: bool,
    /// Lo que se está escribiendo en cada chat: cambiar de uno a otro no manda nada a quien no era.
    drafts: HashMap<Option<EndpointId>, String>,
    /// Los chats privados abiertos, con el nombre de cada persona.
    private: BTreeMap<EndpointId, String>,
    copied: Option<Instant>,
    confirm_close: bool,
    /// De quién se ven el volumen, la voz privada y el chat privado.
    open: Option<EndpointId>,
    /// En una ventana angosta no entran el video y el chat: si se está leyendo.
    reading: bool,
    choosing: Option<Choice>,
    managing: Option<Manage>,
    /// A quién se pidió sacar del grupo y todavía no se confirmó.
    expelling: Option<EndpointId>,
    /// Las cámaras que ya se abrieron solas: si se cierra una, no vuelve a abrirse.
    offered: HashSet<Feed>,
    /// Lo último del grupo que se guardó.
    kept: Option<u32>,
    /// Programas con sonido, mientras están abiertos los ajustes.
    settings: Option<Vec<(u32, String)>>,
    /// La acción a la que se le está eligiendo tecla.
    recording: Option<(Shortcut, Recorder)>,
    problem: Option<Note>,
    /// Lo que se anotó para volver si la app se cae: quiénes están y si se está silenciado.
    noted: Option<Noted>,
    /// Qué parte de cada video se ve, si se lo acercó.
    views: HashMap<Feed, View>,
    /// De quién es la pantalla completa, y cuándo se usó el mouse o el teclado por última vez.
    full: Option<(Feed, Instant)>,
    /// Desde cuándo hay alguien con conexión indirecta.
    indirect: Option<Instant>,
    permit: Permit,
    pen: Pen,
}

type Noted = (Vec<EndpointId>, bool, bool, BTreeMap<EndpointId, String>);

#[derive(Clone, Copy, PartialEq)]
enum Shortcut {
    Talk,
    Mute,
    Whisper,
}

impl Shortcut {
    const ALL: [Self; 3] = [Self::Talk, Self::Mute, Self::Whisper];

    fn name(self) -> &'static str {
        match self {
            Self::Talk => "Hablar",
            Self::Mute => "Silenciar el micrófono",
            Self::Whisper => "Hablar en privado",
        }
    }

    fn of(self, keys: &mut Keys) -> &mut Option<Combo> {
        match self {
            Self::Talk => &mut keys.talk,
            Self::Mute => &mut keys.mute,
            Self::Whisper => &mut keys.whisper,
        }
    }
}

/// Qué pantalla compartir, o qué cámara usar, mientras se elige.
struct Choice {
    targets: Vec<Target>,
    source: Option<Source>,
    height: Option<u32>,
    apps: Vec<(u32, String)>,
    sound: Sound,
}

impl Choice {
    fn is_camera(&self) -> bool {
        matches!(self.targets.first(), Some(Target { source: Source::Camera(_), .. }))
    }
}

/// El tamaño de lo que transmite: lo principal, o la segunda.
fn size_of(member: &Member, extra: bool) -> Option<Size> {
    if extra { member.extra } else { member.sharing }
}

/// La segunda transmisión siempre es la cámara.
fn is_camera(member: &Member, extra: bool) -> bool {
    extra || member.camera
}

/// Lo que se espera oír al compartir algo: el programa de esa ventana, o todo el equipo.
fn usual_sound(source: Option<Source>) -> Sound {
    source.and_then(process_of).map_or(Sound::All, Sound::App)
}

impl Session {
    fn new(room: Arc<Room>, config: &Config, note: Option<Note>) -> Self {
        *room.gains.lock().unwrap() = config.volumes.iter().map(|(name, v)| (name.clone(), gain(*v))).collect();
        apply_voice(&room, config); // Antes de abrir el micrófono.
        Self {
            hotkeys: Hotkeys::start(room.clone(), config.keys.clone()),
            audio: Audio::start(room.clone(), config.mic.clone(), config.speaker.clone()),
            broadcast: None,
            camera: None,
            watching: Vec::new(),
            room,
            talking_to: None,
            focus_chat: false,
            drafts: HashMap::new(),
            private: BTreeMap::new(),
            copied: None,
            confirm_close: false,
            open: None,
            reading: false,
            choosing: None,
            managing: None,
            expelling: None,
            offered: HashSet::new(),
            kept: None,
            settings: None,
            recording: None,
            problem: note,
            noted: None,
            views: HashMap::new(),
            full: None,
            indirect: None,
            permit: Permit::Unknown,
            pen: Pen::default(),
        }
    }

    /// Las pizarras abiertas y de quién son: `None` es la propia.
    fn boards(&self) -> Vec<(Option<EndpointId>, Surface)> {
        let mut found = Vec::new();
        self.room.with_boards(|who, board| found.push((who, board.surface)));
        found
    }

    fn my_board(&self) -> Option<Surface> {
        self.boards().into_iter().find(|(who, _)| who.is_none()).map(|(_, surface)| surface)
    }

    /// Lo que transmito: la pantalla, la cámara o las dos.
    fn mine(&self) -> impl Iterator<Item = &Broadcast> {
        self.broadcast.iter().map(|(screen, _)| screen).chain(&self.camera)
    }

    fn feed_of(&self, mine: &Broadcast) -> Feed {
        Feed { from: self.room.id(), extra: mine.extra }
    }

    /// Lo que transmito, si lo quiero ver.
    fn previews(&self, config: &Config) -> Vec<(Feed, Arc<stream::Screen>)> {
        let shown = self.mine().filter(|_| !config.hide_preview);
        shown.map(|mine| (self.feed_of(mine), mine.screen.clone())).collect()
    }

    /// Anota la sala cuando cambia algo que haría falta para volver a ella.
    fn remember(&mut self) {
        let ids = self.room.peers().iter().map(|p| p.id).collect();
        let (muted, deafened) = (self.room.muted.load(Relaxed), self.room.deafened.load(Relaxed));
        let now = Some((ids, muted, deafened, self.room.whispered()));
        if self.noted != now {
            self.noted = now;
            save_room(Some(&self.room.saved()));
        }
    }

    /// Suelta audio y video, y devuelve la sala para poder despedirse.
    fn finish(self) -> Arc<Room> {
        self.room.clone()
    }
}

/// Pasa a la sala cómo se quiere hablar y qué se quiere oír.
fn apply_voice(room: &Room, config: &Config) {
    room.mic.by_key.store(config.keys.talk.is_some(), Relaxed);
    room.mic.whisper_by_key.store(config.keys.whisper.is_some(), Relaxed);
    room.mic.threshold.store(config.threshold.unwrap_or(SILENCE), Relaxed);
    room.chimes.off.store(config.no_chimes, Relaxed);
}

enum Exit {
    Leave,
    CloseForEveryone,
    /// A otra sala del mismo grupo.
    Move(u32),
}

impl App {
    pub fn new(runtime: tokio::runtime::Handle, notify: Notify) -> Self {
        let updates = Updates {
            runtime: runtime.clone(),
            notify: notify.clone(),
            offer: None,
            getting: None,
            failed: None,
        };
        let returned = guard::is_return();
        let faces = Faces::new(notify.clone(), photo::load());
        let glances = Glances::new(runtime.clone(), notify.clone(), Net::Public);
        let mut app = Self {
            runtime,
            notify,
            config: Config::load(),
            groups: Memberships::load(),
            glances,
            code: String::new(),
            room_name: String::new(),
            kind: Kind::Room,
            scope: Scope::default(),
            selected: None,
            notice: None,
            screen: Screen::Home,
            devices: Devices::load(),
            pictures: Pictures::new(),
            offer: install::offer(),
            returned: returned.map(Note::from),
            updates,
            faces,
            quit: None,
        };
        // Con qué identidad se pregunta quiénes están en los que ya se tenían.
        for group in &app.config.groups {
            if app.groups.known(&group.code).is_none() {
                app.groups.keep(app.groups.get(&group.code, MAIN));
            }
        }
        let room = take_room();
        match room.filter(|_| returned.is_some()) {
            Some(room) => app.enter("Volviendo a la sala…", |name, notify| async move {
                Room::resume(room, &name, Net::Public, notify).await
            }),
            None => app.notice = app.returned.take(),
        }
        if app.config.unread {
            let text = "No se pudieron leer tus grupos y ajustes, que siguen guardados. Cierra Parlanda y vuelve a \
                        abrirla: lo que cambies ahora no se guardará.";
            app.notice = Some(text.to_owned().into());
        }
        app
    }

    /// La última imagen de cada transmisión que se está mirando, incluida la propia.
    pub fn screens(&self) -> Vec<(Feed, SharedId, Size)> {
        let Screen::Inside(session) = &self.screen else { return Vec::new() };
        let watched = session.watching.iter().map(|w| (w.feed, w.screen.clone()));
        let screens = watched.chain(session.previews(&self.config));
        screens.filter_map(|(from, s)| s.picture.lock().unwrap().map(|(id, size)| (from, id, size))).collect()
    }

    /// La ventana lo pide aunque esté minimizada, porque entonces no se dibuja.
    pub fn remember(&mut self) {
        let Screen::Inside(session) = &mut self.screen else { return };
        session.remember();
        // Lo que se decidió en el grupo, y con qué identidad se está en él.
        if let (Some(group), Some(me)) = (&session.room.group, session.room.member()) {
            let now = Some(group.revision.load(Relaxed));
            if session.kept != now {
                session.kept = now;
                self.config.remember(&session.room.title(), &me.code);
                self.groups.keep(me);
            }
        }
    }

    pub fn fullscreen(&self) -> bool {
        matches!(&self.screen, Screen::Inside(session) if session.full.is_some())
    }

    pub fn shutdown(&mut self) {
        if let Screen::Inside(session) = std::mem::replace(&mut self.screen, Screen::Home) {
            let room = session.finish();
            let leave = async { tokio::time::timeout(Duration::from_secs(2), room.leave()).await };
            let _ = self.runtime.block_on(leave);
        }
        save_room(None);
    }

    pub fn show(&mut self, ui: &mut Ui) {
        crate::title::clear();
        self.advance();
        let getting = self.updates.getting.is_some();
        if self.updates.is_ready() {
            self.quit = Some(Quit::Updated);
        } else if getting && self.updates.failed.is_some()
            && let (Screen::Inside(session), Some(offer)) = (&self.screen, self.updates.offer)
        {
            session.room.distrust(offer.from);
        }
        if let Some(note) = self.faces.settle() {
            match &mut self.screen {
                Screen::Inside(session) => session.problem = Some(note),
                _ => self.notice = Some(note),
            }
        }
        match &mut self.screen {
            Screen::Inside(session) => {
                // La latencia y el tipo de enlace cambian sin avisar.
                ui.ctx().request_repaint_after(Duration::from_secs(3));
                // Si se fue quien la tenía no hay a quién pedírsela, salvo que ya se esté bajando.
                if self.updates.getting.is_none() {
                    self.updates.offer = session.room.newer();
                }
                let (config, faces) = (&mut self.config, &mut self.faces);
                let shown = session.show(ui, &self.pictures, config, &mut self.devices, &mut self.updates, faces);
                if let Some(exit) = shown {
                    self.exit(exit);
                }
            }
            _ => self.home(ui),
        }
    }

    /// Pasa de pantalla según lo que haya ocurrido en la red.
    fn advance(&mut self) {
        self.remember();
        for member in self.glances.settle() {
            if let Some(name) = member.name() {
                self.config.rename(name, &member.code);
            }
            self.groups.keep(member);
        }
        match &mut self.screen {
            Screen::Entering { result, .. } => match result.try_recv() {
                Ok(Ok(room)) => {
                    self.code.clear();
                    self.room_name.clear();
                    let returned = self.returned.take();
                    self.screen = Screen::Inside(Session::new(room, &self.config, returned));
                    self.remember();
                }
                Ok(Err(fail)) => {
                    if let Fail::Newer(offer) = fail {
                        self.updates.offer = Some(offer);
                    }
                    self.returned = None;
                    self.notice = Some(fail.to_string().into());
                    self.screen = Screen::Home;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.notice = Some(Fail::Offline.to_string().into());
                    self.screen = Screen::Home;
                }
            },
            Screen::Inside(session) => {
                if let Some(end) = session.room.ended() {
                    save_room(None);
                    let text = match end {
                        End::Closed => format!("Cerraron la sala “{}”.", session.room.info.name),
                        End::Full => Fail::Full.to_string(),
                        End::Expelled => format!("Un admin te sacó del grupo “{}”.", session.room.title()),
                        End::Removed => {
                            let text = format!("Un admin borró el subgrupo donde estabas. Ahora estás en {MAIN_NAME}.");
                            self.returned = Some(text.into());
                            return self.exit(Exit::Move(MAIN));
                        }
                        End::Moved => {
                            let Some(new) = session.room.moved() else { return };
                            let (title, old) = (session.room.title(), session.room.code.clone());
                            self.config.replace(&title, &old, &new.code);
                            self.groups.keep(new);
                            let text = "El grupo cambió de código y ya estás en el nuevo. El anterior no sirve más.";
                            self.returned = Some(Note { glyph: icon::DONE, text: text.into() });
                            return self.exit(Exit::Move(MAIN));
                        }
                    };
                    self.notice = Some(text.into());
                    self.screen = Screen::Home;
                }
            }
            Screen::Home => {}
        }
    }

    fn exit(&mut self, exit: Exit) {
        if let Screen::Inside(session) = std::mem::replace(&mut self.screen, Screen::Home) {
            save_room(None);
            self.faces.drawn.clear();
            let room = session.finish();
            if let (Exit::Move(id), Some(me)) = (&exit, room.member()) {
                self.groups.keep(me);
                let code = room.moved().map_or_else(|| room.code.clone(), |new| new.code);
                let (member, title) = (self.groups.get(&code, *id), room.title());
                let (muted, deafened) = (room.muted.load(Relaxed), room.deafened.load(Relaxed));
                self.enter("Cambiando de sala…", |name, notify| async move {
                    let room = Room::open_group(member, &title, &name, Net::Public, notify).await?;
                    room.muted.store(muted, Relaxed);
                    room.deafened.store(deafened, Relaxed);
                    Ok(room)
                });
            }
            self.runtime.spawn(async move {
                match exit {
                    Exit::Leave | Exit::Move(_) => room.leave().await,
                    Exit::CloseForEveryone => room.close_for_everyone().await,
                }
            });
        }
    }

    fn enter<F>(&mut self, label: &'static str, work: impl FnOnce(String, Notify) -> F)
    where
        F: Future<Output = Result<Arc<Room>, Fail>> + Send + 'static,
    {
        self.config.name = self.config.name.trim().to_owned();
        self.config.save();
        self.notice = None;
        let (tx, result) = mpsc::channel();
        let (work, notify) = (work(self.config.name.clone(), self.notify.clone()), self.notify.clone());
        self.runtime.spawn(async move {
            // Si cancelaron la espera ya no hay quien la reciba: se sale enseguida.
            if let Err(mpsc::SendError(Ok(room))) = tx.send(work.await) {
                room.leave().await;
            }
            notify();
        });
        self.screen = Screen::Entering { label, result };
    }

    fn home(&mut self, ui: &mut Ui) {
        let waiting = match &self.screen {
            Screen::Entering { label, .. } => Some(*label),
            _ => None,
        };
        let has_name = !self.config.name.trim().is_empty();
        let ready = waiting.is_none() && has_name;

        let chosen = self.config.groups.iter().find(|group| Some(&group.code) == self.selected.as_ref()).cloned();
        let member = chosen.as_ref().map(|group| self.groups.get(&group.code, MAIN));
        let mut open = None;
        backdrop(ui, member.as_ref().map_or(Scope::default(), Membership::scope));
        crate::title::show(ui);
        let outer = Margin { left: 8, right: 0, top: 0, bottom: 8 };
        let above = reflection(ui);
        let panel = Panel::left("grupos").exact_size(272.0).resizable(false).show_separator_line(false);
        let panel = panel.frame(glass(Margin::same(16), outer)).show(
            ui,
            |ui| {
                Panel::bottom("version").show_separator_line(false).frame(Frame::new()).show(ui, |ui| {
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.label(weak(format!("Versión {}", dots(firma::current()))));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.link(RichText::new("Licencias").small()).clicked()
                                && let Err(e) = links::licences()
                            {
                                self.notice = Some(format!("No se pudieron abrir las licencias: {e:#}.").into());
                            }
                        });
                    });
                });
                Panel::bottom("sonido").show_separator_line(false).frame(Frame::new()).show(ui, |ui| {
                    if self.devices.pickers(ui, &mut self.config) != (false, false) {
                        self.config.save();
                    }
                    let Some(offer) = self.offer else { return };
                    ui.add_space(8.0);
                    let button = ui.add_enabled_ui(waiting.is_none(), |ui| {
                        tight(ui, Button::new(offer), vec2(ui.available_width(), 40.0))
                    });
                    let hint = "Queda en el menú Inicio y en el escritorio. No pide permisos de administrador.";
                    if button.inner.on_hover_text(hint).clicked() {
                        match install::install() {
                            Ok(()) => self.quit = Some(Quit::Installed),
                            Err(e) => self.notice = Some(format!("No se pudo instalar: {e:#}.").into()),
                        }
                    }
                });
                let new = Button::selectable(chosen.is_none(), ("Crear o entrar con código", egui::Atom::grow()));
                if ui.add(new.min_size(vec2(ui.available_width(), 38.0))).clicked() {
                    self.selected = None;
                }
                ui.add_space(8.0);
                ui.label(strong("Tus grupos"));
                ui.add_space(8.0);
                if self.config.groups.is_empty() {
                    ui.label(weak(
                        "Aquí quedan los grupos que crees o a los que entres. \
                         Su código no cambia, así que pueden volver cuando quieran.",
                    ));
                }
                ScrollArea::vertical().show(ui, |ui| {
                    for group in &self.config.groups {
                        let on = chosen.as_ref().is_some_and(|chosen| chosen.code == group.code);
                        let there = self.glances.count(&group.code).filter(|count| *count > 0);
                        let there = there.map_or(RichText::new(""), |count| RichText::new(count.to_string()).color(LIVE));
                        let face = egui::Id::new("cara");
                        let parts = (egui::Atom::custom(face, Vec2::splat(28.0)), group.name.as_str(), egui::Atom::grow(), there);
                        let size = vec2(ui.available_width(), 42.0);
                        let button = Button::selectable(on, parts).min_size(size).truncate().atom_ui(ui);
                        if let Some(place) = button.rect(face) {
                            badge(ui.painter(), place, &group.name, &group.code);
                        }
                        let mut button = button.response;
                        button.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, on, format!("Grupo {}", group.name)));
                        if let Some(member) = self.groups.known(&group.code).filter(|_| !on) {
                            button = self.glances.hover(button, member);
                        }
                        if button.clicked() {
                            self.selected = Some(group.code.clone());
                        }
                        // Para quien no necesita mirar antes quién está.
                        if button.double_clicked() && ready {
                            open = Some((group.clone(), MAIN));
                        }
                    }
                });
            },
        );
        shine(ui, above, panel.response.rect, outer);

        CentralPanel::no_frame().frame(Frame::new().inner_margin(Margin::symmetric(40, 28))).show(
            ui,
            |ui| {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    ui.set_max_width(ui.available_width().min(400.0));
                    self.updates.show(ui);
                    if show_note(ui, &mut self.notice) {
                        ui.add_space(24.0);
                    }

                    let label = ui.label(strong("Tu nombre"));
                    row(ui, 44.0, |ui| {
                        self.faces.own(ui, 20.0, &self.config.name);
                        ui.add_space(4.0);
                        field(ui, &mut self.config.name, "Cómo te verán tus amigos", MAX_NAME, waiting.is_none())
                            .labelled_by(label.id);
                    });
                    ui.add_space(24.0);

                    if let Some((group, member)) = chosen.as_ref().zip(member.as_ref()) {
                        if let Some(id) = self.glances.detail(ui, &group.name, member, ready) {
                            open = Some((group.clone(), id));
                        }
                        ui.add_space(24.0);
                        let forget = Button::new(RichText::new("Quitar de la lista").small().color(WEAK));
                        let hint = "Para volver necesitarás el código, que te mostramos al quitarlo.";
                        if ui.add_enabled(waiting.is_none(), forget).on_hover_text(hint).clicked() {
                            // Se muestra una vez más, por si fue sin querer.
                            self.notice = Some(format!("Grupo quitado. Su código era {}.", code::pretty(&group.code)).into());
                            self.config.forget(&group.code);
                        }
                        ui.add_space(12.0);
                        return self.waiting(ui, waiting, has_name);
                    }

                    let label = ui.label(title("Entrar a una sala", 18.0));
                    ui.add_space(4.0);
                    let code = code::normalize(&self.code);
                    let mut go = false;
                    ui.horizontal(|ui| {
                        let edit = TextEdit::singleline(&mut self.code)
                            .hint_text(RichText::new("Código de acceso").color(WEAK))
                            .margin(Margin::symmetric(12, 10))
                            .desired_width(ui.available_width() - 108.0)
                            .char_limit(20);
                        let response = ui.add_enabled(waiting.is_none(), edit).labelled_by(label.id);
                        if paste_menu(&response) {
                            self.code.clear(); // Se pega un código entero, no un pedazo.
                        }
                        go |= response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        go |= primary(ui, "Entrar", ready && code.is_some(), 100.0).clicked();
                    });
                    if let Some(code) = code.filter(|_| go && ready) {
                        let member = self.groups.get(&code, MAIN);
                        self.enter("Buscando la sala…", |name, notify| async move {
                            Room::join(member, &name, Net::Public, notify).await
                        });
                    }
                    ui.add_space(24.0);

                    let label = ui.label(title("Crear una sala", 18.0));
                    ui.add_space(4.0);
                    let default_name = match (self.kind, has_name) {
                        (Kind::Group, _) => "Nombre del grupo".into(),
                        (_, true) => format!("Sala de {}", self.config.name.trim()),
                        _ => "Nombre de la sala".into(),
                    };
                    field(ui, &mut self.room_name, &default_name, MAX_NAME, waiting.is_none())
                        .labelled_by(label.id);
                    ui.add_space(8.0);
                    ui.add_enabled_ui(waiting.is_none(), |ui| {
                        let kinds = [(Kind::Room, "Sala temporal", ""), (Kind::Group, "Grupo permanente", "")];
                        segmented(ui, &mut self.kind, &kinds);
                        ui.label(weak(match self.kind {
                            Kind::Room => "El código deja de servir cuando se cierra.",
                            Kind::Group => "El código queda guardado y pueden volver cuando quieran.",
                        }));
                        if self.kind == Kind::Group {
                            ui.add_space(8.0);
                            ui.label(strong("Para qué es"));
                            let most = Scope::ALL.map(|scope| format!("hasta {} personas", scope.capacity()));
                            let scopes: Vec<_> =
                                Scope::ALL.iter().zip(&most).map(|(scope, most)| (*scope, scope.name(), most.as_str())).collect();
                            segmented(ui, &mut self.scope, &scopes);
                            let about = match self.scope {
                                Scope::Gaming => "La pantalla compartida y el chat al frente.",
                                Scope::Education => "Todos en tarjetas. Entran con el micrófono apagado.",
                                Scope::Calls => "Pocos y en tarjetas grandes, aunque no haya cámaras.",
                            };
                            ui.label(weak(format!("{about} No se puede cambiar después.")));
                        }
                    });
                    ui.add_space(12.0);
                    let named = self.kind == Kind::Room || !self.room_name.trim().is_empty();
                    if primary(ui, "Crear", ready && named, 100.0).clicked() {
                        let kind = self.kind;
                        let typed = self.room_name.trim();
                        let room = if typed.is_empty() { default_name } else { typed.to_owned() };
                        // Quien crea un grupo es su primer admin.
                        let member = match kind {
                            Kind::Group => Membership::found(&room, self.scope),
                            Kind::Room => code::generate().into(),
                        };
                        self.enter("Abriendo la sala…", |name, notify| async move {
                            Room::create(kind, &room, member, &name, Net::Public, notify).await
                        });
                    }
                    ui.add_space(16.0);

                    self.waiting(ui, waiting, has_name);
                });
            },
        );
        if let Some((group, id)) = open {
            let member = self.groups.get(&group.code, id);
            self.enter("Abriendo el grupo…", |name, notify| async move {
                Room::open_group(member, &group.name, &name, Net::Public, notify).await
            });
        }
    }

    /// Qué se está esperando, o qué falta para poder entrar.
    fn waiting(&mut self, ui: &mut Ui, waiting: Option<&str>, has_name: bool) {
        if let Some(label) = waiting {
            row(ui, 36.0, |ui| {
                ui.label(label);
                if ui.button("Cancelar").clicked() {
                    self.screen = Screen::Home;
                }
            });
        } else if !has_name {
            ui.label(weak("Escribe tu nombre para crear una sala o entrar."));
        }
    }
}

impl Session {
    fn show(
        &mut self,
        ui: &mut Ui,
        pictures: &Pictures,
        config: &mut Config,
        devices: &mut Devices,
        updates: &mut Updates,
        faces: &mut Faces,
    ) -> Option<Exit> {
        self.follow_video();
        self.room.photo.send_if_modified(|sent| {
            let changed = !Arc::ptr_eq(sent, &faces.mine);
            *sent = faces.mine.clone();
            changed
        });
        self.room.mic.writing.store(ui.ctx().egui_wants_keyboard_input(), Relaxed);
        if let Some((feed, used)) = self.full
            && let Some(picture) = pictures.get(&feed)
        {
            self.previews(config).iter().filter(|(mine, _)| *mine == feed).for_each(|(_, screen)| screen.saw());
            self.full_screen(ui, feed, used, *picture, config, faces);
            return None;
        }
        let scope = self.room.scope();
        backdrop(ui, scope);
        crate::title::show(ui);
        let mut exit = None;
        let wide = ui.available_width() >= THREE_ZONES;
        let outer = Margin::same(8);
        let above = reflection(ui);
        let bar = Panel::bottom("barra")
            .exact_size(BAR + 34.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(glass(Margin::symmetric(12, 9), outer))
            .show(ui, |ui| exit = self.bar(ui, config, faces));
        shine(ui, above, bar.response.rect, outer);

        // El centro es lo que está pasando: un video, algo por elegir, o si no el chat.
        let choosing = self.choosing.is_some() || self.settings.is_some() || self.managing.is_some();
        // En una clase o una llamada lo principal son las personas, aunque nadie tenga cámara.
        let gathered = scope != Scope::Gaming && !self.room.peers().is_empty();
        let written = self.boards().iter().any(|(_, surface)| *surface == Surface::Blank);
        let videos = gathered || written || !self.watching.is_empty() || (self.mine().next().is_some() && !config.hide_preview);
        let busy = choosing || videos;
        let beside = busy && wide && !config.hide_chat;
        let reading = !busy || (!wide && self.reading);
        let outer = Margin { left: 8, right: 0, top: 0, bottom: 0 };
        let above = reflection(ui);
        let people = Panel::left("sala")
            .exact_size(256.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(glass(Margin { left: 6, right: 6, top: 14, bottom: 10 }, outer))
            .show(ui, |ui| {
                if busy && !beside {
                    Panel::bottom("mostrar chat").show_separator_line(false).frame(Frame::new()).show(ui, |ui| {
                        let new = !reading && self.room.with_chat(|lines| lines.iter().any(|line| line.unread));
                        let text = match (reading, new) {
                            (true, _) if choosing => "Volver a lo que elegías",
                            (true, _) if gathered => "Volver a las personas",
                            (true, _) => "Volver al video",
                            (false, true) => "Mostrar chat •",
                            (false, false) => "Mostrar chat",
                        };
                        let text = RichText::new(text).color(if new { ACCENT } else { TEXT });
                        if tight(ui, Button::new(text), vec2(ui.available_width(), 36.0)).clicked() {
                            if wide {
                                config.hide_chat = false;
                                config.save();
                            } else {
                                self.reading = !reading;
                            }
                        }
                    });
                }
                Frame::new().inner_margin(Margin::symmetric(8, 0)).show(ui, |ui| self.heading(ui));
                CentralPanel::no_frame().show(ui, |ui| {
                    if let Some(id) = self.people(ui, config, faces) {
                        exit = Some(Exit::Move(id));
                    }
                });
            });
        shine(ui, above, people.response.rect, outer);
        if beside {
            let outer = Margin { left: 0, right: 8, top: 8, bottom: 0 };
            let above = reflection(ui);
            let panel = Panel::right("chat").exact_size(248.0).resizable(false).show_separator_line(false);
            let panel = panel.frame(glass(Margin::same(12), outer)).show(ui, |ui| {
                let hide = Button::new(RichText::new("Ocultar chat").small());
                if tight(ui, hide, vec2(ui.available_width(), 30.0)).clicked() {
                    config.hide_chat = true;
                    config.save();
                }
                ui.add_space(8.0);
                self.chat(ui);
            });
            shine(ui, above, panel.response.rect, outer);
        }
        let margin = if videos && !choosing && !reading { Margin::same(12) } else { Margin::symmetric(24, 20) };
        CentralPanel::no_frame().frame(Frame::new().inner_margin(margin)).show(ui, |ui| {
            updates.show(ui);
            self.warnings(ui);
            if reading {
                ui.set_max_width(ui.available_width().min(760.0)); // Más ancho cuesta leerlo.
                self.shared(ui);
                self.invite(ui);
                self.chat(ui);
            } else if self.choosing.is_some() {
                self.choose(ui);
            } else if self.settings.is_some() {
                self.sound_settings(ui, config, devices);
            } else if self.managing.is_some() {
                self.manage(ui);
            } else {
                if gathered {
                    self.shared(ui);
                }
                self.videos(ui, pictures, config, faces);
            }
        });
        // Se dejó de elegir una tecla a medias, por el botón que sea: las de siempre vuelven a
        // actuar. Sin la de susurrar, lo que era para uno lo oiría toda la sala.
        if self.settings.is_none() && self.recording.take().is_some() {
            self.hotkeys = Hotkeys::start(self.room.clone(), config.keys.clone());
        }
        exit
    }

    /// Cierra lo que ya terminó: mi transmisión si falló, o la que miraba si dejó de transmitir.
    fn follow_video(&mut self) {
        if let Some(failure) = self.broadcast.as_ref().and_then(|(b, _)| b.failure()) {
            self.broadcast = None;
            self.problem = Some(format!("Dejaste de compartir: {failure}.").into());
        }
        if let Some(failure) = self.camera.as_ref().and_then(Broadcast::failure) {
            self.camera = None;
            self.problem = Some(format!("Se apagó tu cámara: {failure}.").into());
        }
        if self.broadcast.is_none() && self.my_board() == Some(Surface::Screen) {
            self.room.set_board(None); // Era sobre la pantalla que se compartía.
        }
        if self.room.is_admin() {
            self.room.raise_hand(false); // Lo nombraron admin: ya no la necesita.
        }
        let members = self.room.members();
        self.watching.retain(|watching| {
            // Ante un corte se espera: si vuelve, el video sigue solo.
            let member = members.iter().find(|m| m.id == watching.feed.from);
            member.is_some_and(|m| size_of(m, watching.feed.extra).is_some() || m.link == Link::Lost)
        });
        // Las cámaras se abren solas: son la cara de quien está, no algo para elegir. En una clase
        // también lo que comparte quien la da, que además va primero si no entran todas.
        let class = self.room.member().filter(|me| me.scope() == Scope::Education);
        let gives = |m: &Member| class.as_ref().zip(m.card).is_some_and(|(me, card)| me.is_admin(&card));
        let mut there: Vec<_> = members.iter().filter(|m| m.link != Link::Lost).collect();
        there.sort_by_key(|m| !gives(m));
        for member in there {
            for feed in [false, true].map(|extra| Feed { from: member.id, extra }) {
                let opens = is_camera(member, feed.extra) || gives(member);
                if size_of(member, feed.extra).is_none() || !opens {
                    self.offered.remove(&feed);
                } else if matches!(member.link, Link::Direct(_)) && self.has_room(feed) && self.offered.insert(feed) {
                    // Que aparezca una no le saca el chat a quien lo está usando.
                    let reading = self.room.mic.writing.load(Relaxed);
                    self.watch(feed);
                    self.reading = reading;
                }
            }
        }
        let on = |feed| self.watching.iter().any(|w| w.feed == feed) || self.mine().any(|mine| self.feed_of(mine) == feed);
        if self.full.is_some_and(|(feed, _)| !on(feed)) {
            self.full = None;
        }
    }

    /// Quiénes van en el centro: los que tienen cámara primero y, si `everyone`, también los demás.
    fn cards(&self, members: &[Member], config: &Config, faces: &Faces, everyone: bool) -> Vec<Card> {
        let group = self.room.member();
        let camera = self.camera.as_ref().filter(|_| !config.hide_preview).map(|camera| self.feed_of(camera));
        let mut cards: Vec<_> = members
            .iter()
            .map(|m| Card {
                who: Some(m.id),
                name: m.name.clone(),
                photo: m.photo.clone(),
                feed: self.watching.iter().map(|w| w.feed).find(|f| f.from == m.id && is_camera(m, f.extra)),
                speaking: m.speaking,
                muted: m.muted,
                lost: m.link == Link::Lost,
                admin: group.as_ref().zip(m.card).is_some_and(|(me, card)| me.is_admin(&card)),
                hand: m.hand.is_some(),
            })
            .collect();
        cards.push(Card {
            who: None,
            name: self.room.name.clone(),
            photo: faces.mine.clone(),
            feed: camera,
            speaking: self.room.speaking.load(Relaxed),
            muted: self.room.muted.load(Relaxed),
            lost: false,
            admin: false,
            hand: self.room.hand().is_some(),
        });
        let shown = self.room.scope() != Scope::Gaming || cards.iter().any(|card| card.feed.is_some());
        cards.retain(|card| card.feed.is_some() || (everyone && shown));
        cards.sort_by_key(|card| (card.feed.is_none(), !card.admin));
        cards
    }

    fn videos(&mut self, ui: &mut Ui, pictures: &Pictures, config: &mut Config, faces: &mut Faces) {
        let members = self.room.members();
        let me = self.room.id();
        let my_camera = self.camera.as_ref().map(|camera| self.feed_of(camera));
        let own = self.previews(config);
        own.iter().for_each(|(_, screen)| screen.saw());
        let member = |feed: Feed| members.iter().find(|m| m.id == feed.from);
        let camera = |feed: Feed| member(feed).map_or(my_camera == Some(feed), |m| is_camera(m, feed.extra));
        let screens = self.watching.iter().map(|w| w.feed).chain(own.iter().map(|(feed, _)| *feed));
        let screens = screens.filter(|feed| !camera(*feed)).count();
        let boards = self.boards();
        let blanks: Vec<_> = boards.iter().filter(|(_, surface)| *surface == Surface::Blank).map(|(who, _)| *who).collect();
        let cards = self.cards(&members, config, faces, screens + blanks.len() == 0);
        let (places, spots) = stage(ui.available_rect_before_wrap(), screens + blanks.len(), cards.len());
        let teaches = self.room.scope() == Scope::Education && self.room.is_admin();
        let mut chosen = None;

        for (one, place) in cards.iter().zip(spots) {
            let watched = self.watching.iter().map(|w| (w.feed, &w.screen)).chain(own.iter().map(|(f, s)| (*f, s)));
            let screen = one.feed.and_then(|feed| watched.into_iter().find(|(f, _)| *f == feed)).map(|(_, s)| &**s);
            let picture = one.feed.and_then(|feed| pictures.get(&feed).copied());
            let builder = egui::UiBuilder::new().max_rect(place).id_salt(("tarjeta", one.who));
            let action = ui.scope_builder(builder, |ui| card(ui, one, screen, picture, faces)).inner;
            chosen = one.feed.zip(action).or(chosen);
        }
        let mut places = places.into_iter();
        for (who, place) in blanks.into_iter().zip(&mut places) {
            let name = members.iter().find(|m| Some(m.id) == who).map_or("", |m| &m.name);
            let pen = who.is_none().then_some(&mut self.pen);
            let builder = egui::UiBuilder::new().max_rect(place).id_salt(("pizarra", who));
            ui.scope_builder(builder, |ui| blank(ui, &self.room, who, name, pen));
        }
        let shown = self.watching.iter_mut().map(|w| (w.feed, w.screen.clone(), Some(w)));
        let shown = shown.chain(own.into_iter().map(|(feed, screen)| (feed, screen, None)));
        for (feed, screen, watching) in shown.filter(|(feed, ..)| !camera(*feed)) {
            let Some(place) = places.next() else { break };
            let picture = pictures.get(&feed).copied();
            let view = self.views.entry(feed).or_default();
            let builder = egui::UiBuilder::new().max_rect(place).id_salt(feed);
            let who = (feed.from != me).then_some(feed.from);
            let over = boards.contains(&(who, Surface::Screen));
            let drawing = over && who.is_none();
            let pen = (drawing || (teaches && boards.iter().all(|(who, _)| who.is_some()))).then_some(drawing);
            let action = ui.scope_builder(builder, |ui| {
                if drawing {
                    self.pen.tools(ui, &self.room, Surface::Screen);
                }
                let shown = video(ui, &screen, watching, member(feed), picture, view, pen);
                let sheet = shown.place.filter(|_| over).map(|place| Sheet { place, visible: view.visible() });
                if let Some(sheet) = sheet {
                    if drawing {
                        self.pen.draw(ui, &self.room, &shown.response, sheet);
                    }
                    paint(&self.room, who, ui, sheet);
                }
                shown.action
            });
            let action = action.inner;
            chosen = action.map(|action| (feed, action)).or(chosen);
        }
        match chosen {
            Some((_, Action::Draw)) => self.pen.open(&self.room, Surface::Screen),
            Some((feed, Action::Full)) => self.full = Some((feed, Instant::now())),
            Some((feed, Action::Close)) => {
                self.views.remove(&feed);
                if feed.from == me {
                    config.hide_preview = true;
                    config.save();
                }
                self.watching.retain(|w| w.feed != feed);
            }
            None => {}
        }
    }

    fn sound_settings(&mut self, ui: &mut Ui, config: &mut Config, devices: &mut Devices) {
        if self.recording.is_some() {
            return self.record(ui, config);
        }
        let Some(apps) = &self.settings else { return };
        let mut done = false;
        Panel::bottom("listo").show_separator_line(false).frame(Frame::new().inner_margin(Margin { top: 12, ..Margin::ZERO })).show(
            ui,
            |ui| done = primary(ui, "Listo", true, 100.0).clicked() || ui.input(|i| i.key_pressed(Key::Escape)),
        );
        let mut record = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(480.0));
            ui.label(title("Sonido", 18.0));
            ui.add_space(4.0);
            let (mic, speaker) = devices.pickers(ui, config);
            if mic {
                self.audio.choose_mic(config.mic.clone());
            }
            if speaker {
                self.audio.choose_speaker(config.speaker.clone());
            }
            if let Some((broadcast, sound)) = &mut self.broadcast {
                let before = *sound;
                sound_picker(ui, sound, None, apps);
                if *sound != before {
                    broadcast.set_sound(*sound);
                }
            }
            let mut changed = false;
            let mut chimes = !config.no_chimes;
            ui.add_space(4.0);
            if ui.checkbox(&mut chimes, "Avisar con un sonido cuando alguien entra o sale, y al silenciarte").changed() {
                config.no_chimes = !chimes;
                changed = true;
            }

            ui.add_space(24.0);
            ui.label(title("Cuándo se oye tu micrófono", 18.0));
            ui.add_space(4.0);
            let mut by_key = config.keys.talk.is_some();
            if segmented(ui, &mut by_key, &[(false, "Al hablar", ""), (true, "Mientras aprieto una tecla", "")]) {
                if by_key {
                    record = Some(Shortcut::Talk);
                } else {
                    config.keys.talk = None;
                    changed = true;
                }
            }
            if config.keys.talk.is_none() {
                changed |= threshold(ui, &mut config.threshold, self.room.mic.level.load(Relaxed));
            }

            ui.add_space(24.0);
            ui.label(title("Teclas", 18.0));
            ui.label(weak("Sirven también dentro del juego. Elige alguna que no uses para jugar ni para escribir."));
            ui.add_space(4.0);
            for shortcut in Shortcut::ALL {
                let combo = shortcut.of(&mut config.keys);
                if shortcut == Shortcut::Talk && combo.is_none() {
                    continue; // Se activa arriba.
                }
                row(ui, 36.0, |ui| {
                    row_label(ui, 170.0, shortcut.name());
                    let text = combo.as_ref().map_or("Elegir tecla…".into(), Combo::name);
                    let button = ui.add(Button::new(text).truncate().min_size(vec2(150.0, 32.0)));
                    let name = format!("Tecla para {}", shortcut.name().to_lowercase());
                    button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
                    if button.clicked() {
                        record = Some(shortcut);
                    }
                    let remove = format!("Quitar la tecla para {}", shortcut.name().to_lowercase());
                    if shortcut != Shortcut::Talk
                        && combo.is_some()
                        && icon_button(ui, icon::REMOVE, &remove, &remove, 32.0).clicked()
                    {
                        *combo = None;
                        changed = true;
                    }
                });
            }
            ui.label(weak("Para hablar en privado, toca primero a la persona en la lista y elige “Hablarle en privado”."));
            if mic || speaker || changed {
                config.save();
            }
            if changed {
                apply_voice(&self.room, config);
                drop(self.hotkeys.take()); // Dos a la vez silenciarían dos veces.
                self.hotkeys = Hotkeys::start(self.room.clone(), config.keys.clone());
            }
        });
        if let Some(shortcut) = record {
            // Las que ya estaban no actúan mientras se elige.
            self.hotkeys = None;
            ui.ctx().memory_mut(|m| m.stop_text_input());
            self.recording = Some((shortcut, Recorder::start()));
        }
        if done {
            self.settings = None;
        }
    }

    /// Espera la tecla. Sin otros controles a la vista, para que apretarla no active ninguno.
    fn record(&mut self, ui: &mut Ui, config: &mut Config) {
        let Some((shortcut, recorder)) = &mut self.recording else { return };
        let shortcut = *shortcut;
        ui.label(title(format!("Tecla para {}", shortcut.name().to_lowercase()), 18.0));
        ui.add_space(4.0);
        ui.label("Aprieta la tecla, la combinación o el botón lateral del mouse.");
        ui.label(weak("Esc para cancelar."));
        ui.ctx().request_repaint_after(Duration::from_millis(10));
        let Some(combo) = recorder.poll() else { return };
        self.recording = None;
        let taken = Shortcut::ALL.into_iter().find(|s| *s != shortcut && s.of(&mut config.keys).as_ref() == Some(&combo));
        if let Some(other) = taken {
            let text = format!("{} ya se usa para {}. Elige otra.", combo.name(), other.name().to_lowercase());
            self.problem = Some(text.into());
        } else if !combo.is_escape() {
            self.problem = None;
            *shortcut.of(&mut config.keys) = Some(combo);
            config.save();
            apply_voice(&self.room, config);
        }
        self.hotkeys = Hotkeys::start(self.room.clone(), config.keys.clone());
    }

    /// Los controles están mientras se mueve el mouse o se usa el teclado, y un momento más.
    fn full_screen(
        &mut self,
        ui: &mut Ui,
        feed: Feed,
        used: Instant,
        picture: (TextureId, Size),
        config: &Config,
        faces: &mut Faces,
    ) {
        let area = ui.ctx().content_rect();
        let response = ui.allocate_rect(area, Sense::click_and_drag());
        ui.painter().rect_filled(area, CornerRadius::ZERO, Color32::BLACK);
        let view = self.views.entry(feed).or_default();
        let place = picture_in(ui, area, &response, picture, view, true);
        let visible = view.visible();
        let who = (feed.from != self.room.id()).then_some(feed.from);
        // La segunda transmisión es siempre la cámara.
        if !feed.extra && self.boards().contains(&(who, Surface::Screen)) {
            paint(&self.room, who, ui, Sheet { place, visible });
        }

        let size = vec2((area.width() - 48.0).min(860.0), BAR + 18.0);
        let bar = egui::Rect::from_center_size(area.center_bottom() - vec2(0.0, size.y / 2.0 + 24.0), size);
        let using = ui.input(|i| {
            let key = i.events.iter().any(|e| matches!(e, egui::Event::Key { .. }));
            let over = i.pointer.hover_pos().is_some_and(|at| bar.contains(at));
            key || over || i.pointer.any_down() || i.pointer.delta() != Vec2::ZERO
        });
        let used = if using { Instant::now() } else { used };
        self.full = Some((feed, used));
        let mut leave = response.double_clicked() || ui.input(|i| i.key_pressed(Key::Escape));
        if let Some(left) = Duration::from_secs(3).checked_sub(used.elapsed()) {
            ui.ctx().request_repaint_after(left);
            leave |= self.full_screen_bar(ui, bar, feed, config, faces);
        } else {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        }
        if leave {
            self.full = None;
        }
    }

    /// Devuelve si pidieron salir de la pantalla completa.
    fn full_screen_bar(
        &mut self,
        ui: &mut Ui,
        bar: egui::Rect,
        feed: Feed,
        config: &Config,
        faces: &mut Faces,
    ) -> bool {
        const SPACE: f32 = 8.0;
        const WIDTH: f32 = 88.0;
        // Para que un clic entre dos botones no le llegue al video.
        ui.interact(bar, ui.id().with("controles"), Sense::click_and_drag());
        ui.painter().rect(bar, CornerRadius::same(ROUND), SMOKE, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        let inside = bar.shrink2(vec2(16.0, 9.0));
        let last = |i: f32| {
            let right = inside.right() - i * (WIDTH + SPACE);
            egui::Rect::from_min_max(egui::pos2(right - WIDTH, inside.top()), egui::pos2(right, inside.bottom()))
        };
        self.voice_buttons(ui, last(2.0), last(1.0));
        let leave = bar_button(ui, last(0.0), &[(icon::SMALL, 16.0), ("Achicar", 13.0)], "Salir de pantalla completa", None);

        let rest = egui::Rect::from_min_max(inside.min, egui::pos2(last(2.0).left() - 16.0, inside.bottom()));
        let (mine, theirs) = rest.split_left_right_at_fraction(0.5);
        let place = |rect, layout| egui::UiBuilder::new().max_rect(rect).layout(layout);
        ui.scope_builder(place(mine, Layout::left_to_right(Align::Center)), |ui| self.heard(ui, config, faces));
        let members = self.room.members();
        if let Some(watching) = self.watching.iter_mut().find(|w| w.feed == feed)
            && let Some(member) = members.iter().find(|m| m.id == feed.from)
        {
            ui.scope_builder(place(theirs, Layout::right_to_left(Align::Center)), |ui| {
                if !is_camera(member, feed.extra) {
                    stream_sound(ui, watching, &member.name, true);
                }
                ui.add(Label::new(strong(&member.name)).truncate());
            });
        }
        leave.clicked()
    }

    fn choose(&mut self, ui: &mut Ui) {
        let Some(choice) = &mut self.choosing else { return };
        let (mut start, mut cancel) = (false, false);
        let camera = choice.is_camera();
        ui.label(title(if camera { "¿Qué cámara usas?" } else { "Compartir pantalla" }, 18.0));
        ui.add_space(4.0);
        Panel::bottom("calidad")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { top: 16, ..Margin::ZERO }))
            .show(ui, |ui| {
                if camera {
                    ui.horizontal(|ui| {
                        start = primary(ui, "Activar", choice.source.is_some(), 120.0).clicked();
                        cancel = ui.add(Button::new("Cancelar").min_size(vec2(0.0, 40.0))).clicked();
                    });
                    return;
                }
                ui.label(strong("Resolución, siempre a 60 FPS"));
                let heights =
                    [(None, "Original", ""), (Some(1440), "1440p", ""), (Some(1080), "1080p", ""), (Some(720), "720p", "")];
                segmented(ui, &mut choice.height, &heights);
                let height = choice.height.unwrap_or(2160);
                let rate = bitrate_for(output_size((height * 16 / 9, height), None)) / 1_000_000;
                let upto = if choice.height.is_none() { "hasta " } else { "" };
                ui.label(weak(format!(
                    "Usa {upto}unos {rate} Mbps de tu subida por cada persona que mire. \
                     Si la conexión no alcanza, baja la calidad y no los FPS."
                )));
                ui.add_space(8.0);
                sound_picker(ui, &mut choice.sound, choice.source.and_then(process_of), &choice.apps);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    start = primary(ui, "Compartir", choice.source.is_some(), 120.0).clicked();
                    cancel = ui.add(Button::new("Cancelar").min_size(vec2(0.0, 40.0))).clicked();
                });
            });
        CentralPanel::no_frame().show(ui, |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for (i, target) in choice.targets.iter().enumerate() {
                    let window = matches!(target.source, Source::Window(_));
                    if window && (i == 0 || !matches!(choice.targets[i - 1].source, Source::Window(_))) {
                        ui.add_space(12.0);
                        ui.label(strong("Una ventana"));
                    }
                    let chosen = choice.source == Some(target.source);
                    let button = Button::selectable(chosen, (target.name.as_str(), egui::Atom::grow()))
                        .min_size(vec2(ui.available_width(), 36.0))
                        .truncate();
                    if ui.add(button).clicked() {
                        // El sonido acompaña a lo elegido, salvo que ya hayan pedido otro.
                        if choice.sound == usual_sound(choice.source) {
                            choice.sound = usual_sound(Some(target.source));
                        }
                        choice.source = Some(target.source);
                    }
                }
            });
        });
        if start && let Some(source) = choice.source {
            let (height, sound) = (choice.height, choice.sound);
            if camera { self.start_camera(source) } else { self.start_screen(source, height, sound) }
        }
        if start || cancel || ui.input(|i| i.key_pressed(Key::Escape)) {
            self.choosing = None;
        }
    }

    /// La pantalla va siempre en la transmisión principal, que es la que ven las versiones viejas.
    fn start_screen(&mut self, source: Source, height: Option<u32>, sound: Sound) {
        let camera = self.camera.take_if(|camera| !camera.extra).map(|camera| {
            let source = camera.source;
            camera.hand_over(); // Quien la miraba pasa a ver la pantalla sin tocar nada.
            source
        });
        self.broadcast = Some((Broadcast::start(self.room.clone(), source, height, sound, false), sound));
        if let Some(source) = camera {
            self.start_camera(source);
        }
        self.views.remove(&self.room.id().into());
    }

    fn start_camera(&mut self, source: Source) {
        let extra = self.broadcast.is_some();
        self.camera = Some(Broadcast::start(self.room.clone(), source, None, Sound::Off, extra));
        self.views.remove(&Feed { from: self.room.id(), extra });
    }

    fn heading(&mut self, ui: &mut Ui) {
        ui.add(Label::new(title(self.room.title(), 18.0)).truncate());
        row(ui, 28.0, |ui| {
            ui.label(RichText::new(code::pretty(&self.room.code)).monospace().color(WEAK));
            self.copy_button(ui);
        });
        let place = match (self.room.member(), &self.room.group) {
            (Some(me), Some(group)) if !me.subgroups().is_empty() => {
                me.subgroup(group.here).unwrap_or(MAIN_NAME.into())
            }
            _ => "la sala".into(),
        };
        let count = self.room.members().len() + 1;
        ui.add(Label::new(weak(format!("{count} de {} en {place}", self.room.capacity()))).truncate());
        ui.add_space(8.0);
    }

    /// Si se puede mirar algo más. Las cámaras son chicas, y entran las de toda una sala común.
    fn has_room(&self, feed: Feed) -> bool {
        let members = self.room.members();
        let camera = |feed: Feed| members.iter().any(|m| m.id == feed.from && is_camera(m, feed.extra));
        let most = if camera(feed) { MAX_CAMERAS } else { MAX_STREAMS };
        self.watching.iter().filter(|w| camera(w.feed) == camera(feed)).count() < most
    }

    fn watch(&mut self, feed: Feed) {
        if self.has_room(feed) && self.watching.iter().all(|w| w.feed != feed) {
            self.watching.push(Watching::start(self.room.clone(), feed));
        }
        self.reading = false;
    }

    /// Lo que transmite y todavía no se mira.
    fn unwatched(&self, member: &Member) -> Vec<Feed> {
        let feeds = [false, true].into_iter().filter(|extra| size_of(member, *extra).is_some());
        let feeds = feeds.map(|extra| Feed { from: member.id, extra });
        feeds.filter(|feed| self.watching.iter().all(|w| w.feed != *feed)).collect()
    }

    /// Quiénes transmiten algo que todavía no se mira.
    fn shared(&mut self, ui: &mut Ui) {
        let mut members = self.room.members();
        members.retain(|m| !self.unwatched(m).is_empty());
        let names: Vec<_> = members.iter().map(|m| m.name.as_str()).collect();
        let cameras = members.iter().filter(|m| m.sharing.is_none() || m.camera).count();
        let (one, several) = match cameras {
            0 => ("comparte su pantalla", "comparten su pantalla"),
            n if n == members.len() => ("activó su cámara", "activaron su cámara"),
            _ => ("", "comparten su pantalla o su cámara"),
        };
        let (text, button) = match names.split_last() {
            None => return,
            Some((name, [])) => (format!("{name} {one}"), "Ver"),
            Some((last, rest)) => (format!("{} y {last} {several}", rest.join(", ")), "Ver todas"),
        };
        let glyph = if cameras == members.len() { icon::VIDEO } else { icon::SCREEN };
        let mut watch = false;
        Frame::new().fill(RAISED).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(14, 8)).show(ui, |ui| {
            row(ui, 40.0, |ui| {
                ui.label(RichText::new(glyph).color(LIVE).size(16.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    watch = primary(ui, button, true, 100.0).clicked();
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(Label::new(text).truncate()));
                });
            });
        });
        if watch {
            members.iter().flat_map(|m| self.unwatched(m)).collect::<Vec<_>>().into_iter().for_each(|f| self.watch(f));
        }
        ui.add_space(12.0);
    }

    /// Mientras no hay nadie más, lo importante es el código.
    fn invite(&mut self, ui: &mut Ui) {
        if !self.room.peers().is_empty() {
            return;
        }
        let entry = self.room.entry();
        let text = match entry {
            Entry::Open => "Comparte el código para que entren",
            Entry::Opening if self.room.info.kind == Kind::Group => "Buscando a tu grupo…",
            Entry::Opening => "Preparando el código…",
            Entry::Offline => "Sin conexión: todavía no pueden entrar. Reintentando…",
        };
        ui.label(title(text, 18.0));
        ui.add_space(4.0);
        row(ui, 34.0, |ui| {
            let color = if entry == Entry::Open { TEXT } else { WEAK };
            let code = RichText::new(code::pretty(&self.room.code)).color(color);
            ui.label(code.font(FontId::monospace(26.0)));
            self.copy_button(ui);
        });
        ui.add_space(24.0);
    }

    /// Los demás, siempre en el mismo lugar. Al tocar a alguien se ve lo que se puede hacer con él.
    /// Devuelve a qué otra sala del grupo hay que pasar, si la eligieron.
    fn people(&mut self, ui: &mut Ui, config: &mut Config, faces: &mut Faces) -> Option<u32> {
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut show_mine = false;
            for broadcast in self.mine() {
                let camera = matches!(broadcast.source, Source::Camera(_));
                let status = match broadcast.viewers() {
                    0 => "Nadie mira todavía".into(),
                    n => {
                        let fps = broadcast.screen.meter.fps.load(Relaxed);
                        let light = match broadcast.screen.light.load(Relaxed) {
                            0 => String::new(),
                            light => format!(", {light} con menos calidad por su conexión"),
                        };
                        format!("Te mira{} {n}, {fps} FPS{light}", if n == 1 { "" } else { "n" })
                    }
                };
                let screen = config.hide_preview.then_some(true);
                let name = if camera { "Tu cámara" } else { "Tu pantalla" };
                let row = Person { name, status: &status, color: LIVE, screen, camera, ..Person::default() };
                show_mine |= row.show(ui, self.feed_of(broadcast)).watch;
            }
            if show_mine {
                config.hide_preview = false;
                config.save();
                self.reading = false;
            }
            let group = self.room.member();
            let members = self.room.members();
            if members.is_empty() {
                ui.add_space(4.0);
                Frame::new().inner_margin(Margin::symmetric(8, 0)).show(ui, |ui| {
                    ui.label(weak("Aquí aparecen los demás cuando entran."));
                });
            }
            let whispered = self.room.whispered();
            let mut hands: Vec<_> = members.iter().filter_map(|m| m.hand).chain(self.room.hand()).collect();
            hands.sort();
            for member in members {
                let marked = whispered.contains_key(&member.id);
                let known = group.as_ref().zip(member.card);
                let (status, color) = match &member {
                    m if m.link == Link::Lost => ("Reconectando…".into(), ACCENT),
                    Member { hand: Some(since), .. } => {
                        let place = hands.iter().filter(|other| *other <= since).count();
                        (format!("Pide hablar, {place}.º"), ACCENT)
                    }
                    _ if known.is_some_and(|(me, card)| me.is_muted(&card)) => ("Lo silenció un admin".into(), DANGER),
                    m if m.deafened => ("No escucha".into(), WEAK),
                    _ if marked => match &config.keys.whisper {
                        Some(key) if self.room.whispering_to().is_none() => {
                            (format!("En privado con {}", key.name()), ACCENT)
                        }
                        _ => ("Le hablas en privado".into(), ACCENT),
                    },
                    m if m.muted => ("Silenciado".into(), WEAK),
                    m if m.speaking && m.whispers => ("Te habla en privado".into(), ACCENT),
                    m if m.speaking => ("Hablando".to_owned(), LIVE),
                    _ => ("Escuchando".into(), WEAK),
                };
                let pending = self.unwatched(&member);
                let screen = match member.sharing.or(member.extra) {
                    Some(_) if pending.is_empty() => Some(false),
                    Some(_) if pending.iter().any(|feed| self.has_room(*feed)) => Some(true),
                    _ => None,
                };
                let open = self.open == Some(member.id);
                let row = Person {
                    name: &member.name,
                    status: &status,
                    color,
                    speaking: member.speaking,
                    // Quien no escucha tampoco habla: alcanza con un icono.
                    off: member.muted.then_some(if member.deafened { icon::SOUND_OFF } else { icon::MIC_OFF }),
                    screen,
                    camera: member.sharing.is_none() || member.camera,
                    open: Some(open),
                    admin: known.is_some_and(|(me, card)| me.is_admin(&card)),
                    marked,
                    hand: member.hand.is_some(),
                    photo: faces.get(ui.ctx(), Some(member.id), &member.photo, 16.0),
                };
                let fill = if open { RAISED } else { Color32::TRANSPARENT };
                Frame::new().fill(fill).corner_radius(CornerRadius::same(8)).show(ui, |ui| {
                    let done = row.show(ui, member.id.into());
                    if done.watch {
                        pending.into_iter().for_each(|feed| self.watch(feed));
                    }
                    if done.toggle {
                        self.open = (!open).then_some(member.id);
                        self.expelling = None;
                    }
                    if open {
                        let margin = Margin { left: 10, right: 10, top: 4, bottom: 10 };
                        Frame::new().inner_margin(margin).show(ui, |ui| self.person_actions(ui, config, &member, marked));
                    }
                });
            }
            self.rooms(ui)
        })
        .inner
    }

    /// Volumen, susurro, mensaje y conexión de una persona.
    fn person_actions(&mut self, ui: &mut Ui, config: &mut Config, member: &Member, marked: bool) {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.weak_bg_fill = HOVER; // El fondo ya tiene el color de los botones.
        widgets.hovered.weak_bg_fill = PRESS;
        let mut volume = config.volumes.get(&member.name).copied().unwrap_or(100.0);
        row(ui, 24.0, |ui| {
            ui.label(RichText::new(icon::SOUND).size(14.0).color(WEAK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_sized(vec2(40.0, 20.0), Label::new(weak(format!("{volume:.0} %"))));
                ui.spacing_mut().slider_width = ui.available_width();
                let slider = slider(ui, Slider::new(&mut volume, 0.0..=200.0).step_by(5.0));
                let name = format!("Volumen de {}", member.name);
                slider.widget_info(|| WidgetInfo::slider(true, volume as f64, &name));
                if slider.changed() {
                    self.room.gains.lock().unwrap().insert(member.name.clone(), gain(volume));
                    config.volumes.insert(member.name.clone(), volume);
                }
                if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                    config.save(); // Ya lo soltó.
                }
            });
        });
        let size = vec2(ui.available_width(), 32.0);
        let text = if marked { "Dejar de hablarle en privado" } else { "Hablarle en privado" };
        let mut button = Button::new(RichText::new(text).small().color(if marked { ON_ACCENT } else { TEXT }));
        if marked {
            button = button.fill(ACCENT);
        }
        let name = format!("{text} a {}", member.name);
        let whisper = tight(ui, button, size);
        whisper.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
        let hint = format!("Tu voz la oye solo {}. El resto de la sala no se entera de lo que dices.", member.name);
        if whisper.on_hover_text(hint).clicked() {
            self.room.toggle_whisper(member.id, &member.name);
        }
        let enabled = member.private && member.link != Link::Lost;
        let old = "Tiene una versión anterior: para escribirle en privado tiene que actualizar.";
        ui.add_enabled_ui(enabled, |ui| {
            let name = format!("Chat privado temporal con {}", member.name);
            let message = tight(ui, Button::new(RichText::new("Chat privado temporal").small()), size);
            message.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, &name));
            let hint = format!("Solo lo leen {} y tú. No se guarda: se borra al salir de la sala.", member.name);
            let why = if member.private { "Reconectando…" } else { old };
            if message.on_hover_text(hint).on_disabled_hover_text(why).clicked() {
                self.talking_to = Some(member.id);
                self.focus_chat = true;
                self.private.insert(member.id, member.name.clone());
                self.reading = true;
                config.hide_chat = false;
            }
        });
        let (link, color) = match member.link {
            Link::Direct(rtt) => (format!("Conexión directa, {} ms", rtt.as_millis().max(1)), WEAK),
            Link::Relay(rtt) => (format!("Conexión indirecta, {} ms", rtt.as_millis()), ACCENT),
            Link::Lost => ("Sin conexión".into(), ACCENT),
        };
        let link = ui.label(RichText::new(link).small().color(color));
        if let Link::Relay(_) = member.link {
            link.on_hover_text("Pasa por un servidor intermedio: llega más tarde y el video se ve entrecortado.");
        }
        self.admin_actions(ui, member);
    }

    fn copy_button(&mut self, ui: &mut Ui) {
        let left = self.copied.and_then(|at| Duration::from_secs(2).checked_sub(at.elapsed()));
        let glyph = if let Some(left) = left {
            ui.ctx().request_repaint_after(left);
            icon::DONE
        } else {
            icon::COPY
        };
        let name = if left.is_some() { "Código copiado" } else { "Copiar código" };
        if icon_button(ui, glyph, name, name, 28.0).clicked() {
            ui.ctx().copy_text(code::pretty(&self.room.code));
            self.copied = Some(Instant::now());
        }
    }

    /// Quién me oye y los controles, siempre en el mismo lugar.
    fn bar(&mut self, ui: &mut Ui, config: &Config, faces: &mut Faces) -> Option<Exit> {
        const SPACE: f32 = 8.0;
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::hover());
        let (size, end) = if area.width() > 860.0 { (88.0, 84.0) } else { (66.0, 70.0) };
        let ends = if self.room.is_creator() { 2.0 } else { 1.0 };
        let class = self.room.scope() == Scope::Education;
        let free = area.width() - (size + SPACE) * if class { 6.0 } else { 5.0 } - (end + SPACE) * ends;
        let mine = free.min(300.0);
        let gap = (free - mine) / 2.0;
        let at = |x: f32, width: f32| egui::Rect::from_min_size(area.min + vec2(x, 0.0), vec2(width, BAR));
        let control = |i: f32| at(mine + SPACE + gap + i * (size + SPACE), size);
        let last = |i: f32| at(area.width() - (i + 1.0) * end - i * SPACE, end);
        let layout = Layout::left_to_right(Align::Center);
        ui.scope_builder(egui::UiBuilder::new().max_rect(at(0.0, mine)).layout(layout), |ui| {
            if self.confirm_close {
                ui.add(Label::new("Todos saldrán y se borrará el chat.").wrap());
            } else {
                self.heard(ui, config, faces);
            }
        });

        self.voice_buttons(ui, control(0.0), control(1.0));
        self.video_button(ui, control(2.0), false);
        self.video_button(ui, control(3.0), true);
        if class {
            self.class_button(ui, control(4.0));
        }
        let lines = [(icon::SETTINGS, 16.0), ("Ajustes", 13.0)];
        let open = self.settings.is_some().then_some(ON);
        if bar_button(ui, control(if class { 5.0 } else { 4.0 }), &lines, "Ajustes de sonido y teclas", open).clicked() {
            self.settings = if self.settings.is_some() { None } else { Some(apps()) };
            self.choosing = None;
            self.managing = None;
            self.reading = false;
        }

        if self.confirm_close {
            // "Cancelar" queda donde estaba "Cerrar para todos": un doble clic no echa a nadie.
            if bar_button(ui, last(1.0), &[("Cancelar", 13.0)], "Cancelar", None).clicked()
                || ui.input(|i| i.key_pressed(Key::Escape))
            {
                self.confirm_close = false;
            }
            let close = bar_button(ui, last(0.0), &[("Cerrar", 13.0), ("sala", 13.0)], "Cerrar sala", Some(OFF));
            return close.clicked().then_some(Exit::CloseForEveryone);
        }
        if self.room.is_creator() {
            let lines = [("Cerrar", 13.0), ("para todos", 13.0)];
            self.confirm_close = bar_button(ui, last(1.0), &lines, "Cerrar para todos", None).clicked();
        }
        bar_button(ui, last(0.0), &[("Salir", 15.0)], "Salir", None).clicked().then_some(Exit::Leave)
    }

    /// En una clase: la pizarra para quien la da, y la mano para los demás.
    fn class_button(&mut self, ui: &mut Ui, place: egui::Rect) {
        if !self.room.is_admin() {
            let up = self.room.hand().is_some();
            let (text, name) = if up { ("Bajar", "Bajar la mano") } else { ("Levantar", "Levantar la mano") };
            if bar_button(ui, place, &[(icon::HAND, 16.0), (text, 13.0)], name, up.then_some(ON)).clicked() {
                self.room.raise_hand(!up);
            }
            return;
        }
        let open = self.my_board().is_some();
        let (text, name, look) = match open {
            true if self.pen.is_closing() => ("¿Cerrar?", "Toca otra vez para cerrarla: se borra lo dibujado", Some(OFF)),
            true => ("Pizarra", "Cerrar la pizarra", Some(ON)),
            false => ("Pizarra", "Abrir una pizarra", None),
        };
        if !bar_button(ui, place, &[(icon::BOARD, 16.0), (text, 13.0)], name, look).clicked() {
            return;
        }
        let away = self.reading || self.choosing.is_some() || self.settings.is_some() || self.managing.is_some();
        (self.reading, self.choosing, self.settings, self.managing) = (false, None, None, None);
        match open {
            false => self.pen.open(&self.room, Surface::Blank),
            true if away => {} // Estaba tapada: alcanza con volver a ella.
            true => self.pen.close(&self.room),
        }
    }

    /// Compartir la pantalla o la cámara. Las dos a la vez, solo un admin.
    fn video_button(&mut self, ui: &mut Ui, place: egui::Rect, camera: bool) {
        let (glyph, text, name) =
            if camera { (icon::VIDEO, "Cámara", "Activar la cámara") } else { (icon::SCREEN, "Compartir", "Compartir pantalla") };
        let (on, other) = (self.broadcast.is_some(), self.camera.is_some());
        let (on, other) = if camera { (other, on) } else { (on, other) };
        if on {
            let (text, name) = if camera { ("Apagar", "Apagar la cámara") } else { ("Detener", "Dejar de compartir") };
            if bar_button(ui, place, &[(glyph, 16.0), (text, 13.0)], name, Some(OFF)).clicked() {
                if camera { self.camera = None } else { self.broadcast = None }
            }
            return;
        }
        let members = self.room.members();
        let screens = members.iter().filter(|m| m.sharing.is_some() && !m.camera).count();
        let why = match () {
            _ if other && !self.room.is_admin() && camera => {
                "Para usar la cámara deja de compartir la pantalla. Las dos a la vez, solo un admin del grupo."
            }
            _ if other && !self.room.is_admin() => {
                "Para compartir la pantalla apaga la cámara. Las dos a la vez, solo un admin del grupo."
            }
            _ if !camera && screens >= MAX_STREAMS => "Ya hay 5 pantallas compartidas, el máximo.",
            _ => "",
        };
        let open = self.choosing.as_ref().is_some_and(|choice| choice.is_camera() == camera).then_some(ON);
        let builder = egui::UiBuilder::new().max_rect(place).id_salt(name);
        let clicked = ui.scope_builder(builder, |ui| {
            if !why.is_empty() {
                ui.disable();
            }
            let response = bar_button(ui, place, &[(glyph, 16.0), (text, 13.0)], name, open);
            response.on_disabled_hover_text(why).clicked()
        });
        if !clicked.inner {
            return;
        }
        self.settings = None;
        self.managing = None;
        self.choosing = None;
        self.problem = None;
        self.reading = false;
        if !camera {
            let targets = targets();
            let source = targets.first().map(|t| t.source);
            let (apps, sound) = (apps(), usual_sound(source));
            self.choosing = Some(Choice { targets, source, height: Some(1080), apps, sound });
            return;
        }
        let targets = cameras();
        match targets[..] {
            [] => self.problem = Some("No se encontró ninguna cámara. Conecta una y vuelve a tocar “Cámara”.".to_owned().into()),
            [Target { source, .. }] => self.start_camera(source),
            _ => {
                let source = targets.first().map(|t| t.source);
                self.choosing = Some(Choice { targets, source, height: None, apps: Vec::new(), sound: Sound::Off });
            }
        }
    }

    fn voice_buttons(&self, ui: &mut Ui, mic: egui::Rect, sound: egui::Rect) {
        let (muted, deafened) = (self.room.muted.load(Relaxed), self.room.deafened.load(Relaxed));
        let (glyph, text, name) = if muted {
            (icon::MIC_OFF, "Silenciado", "Activar micrófono")
        } else {
            (icon::MIC, "Micrófono", "Silenciar micrófono")
        };
        if bar_button(ui, mic, &[(glyph, 16.0), (text, 13.0)], name, muted.then_some(OFF)).clicked() {
            self.room.set_muted(!muted);
        }
        let (glyph, text, name) = if deafened {
            (icon::SOUND_OFF, "No oyes", "Volver a oír a los demás")
        } else {
            (icon::SOUND, "Oír", "Dejar de oír a los demás")
        };
        if bar_button(ui, sound, &[(glyph, 16.0), (text, 13.0)], name, deafened.then_some(OFF)).clicked() {
            self.room.set_deafened(!deafened);
        }
    }

    /// Quién oye lo que digo, siempre a la vista: es fácil olvidarse de que se está susurrando.
    fn heard(&mut self, ui: &mut Ui, config: &Config, faces: &mut Faces) {
        let (who, detail, color) = who_hears(&self.room, &config.keys);
        if ui.available_width() > 230.0 {
            faces.own(ui, 20.0, &self.room.name);
            ui.add_space(4.0);
        }
        let whispers = !self.room.whispered().is_empty();
        let width = ui.available_width() - if whispers { 36.0 } else { 0.0 };
        ui.allocate_ui_with_layout(vec2(width, 42.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add(Label::new(title(who, 16.0).color(color)).truncate());
            ui.add(Label::new(weak(detail)).truncate());
        });
        let stop = "Dejar de hablar en privado";
        if whispers && icon_button(ui, icon::REMOVE, stop, stop, 28.0).clicked() {
            self.room.stop_whispering();
        }
    }

    fn warnings(&mut self, ui: &mut Ui) {
        let mic = "No se puede usar el micrófono. Conecta uno y revisa el permiso en \
                   Configuración > Privacidad > Micrófono.";
        let speaker = "No hay salida de sonido. Conecta auriculares o altavoces.";
        let sound = "No se puede capturar el sonido: hace falta Windows 10 versión 2004 o más nueva. \
                     El video sigue.";
        for text in [
            self.broadcast.as_ref().is_some_and(|(b, _)| b.sound_failed()).then_some(sound),
            self.audio.mic_failed().then_some(mic),
            self.audio.speaker_failed().then_some(speaker),
        ]
        .into_iter()
        .flatten()
        {
            banner(ui, icon::WARNING, text, 0.0, |_| ());
            ui.add_space(12.0);
        }
        if show_note(ui, &mut self.problem) {
            ui.add_space(12.0);
        }
        self.firewall(ui);
    }

    /// Si alguien quedó con conexión indirecta y lo que falta es el permiso de Windows, lo ofrece.
    fn firewall(&mut self, ui: &mut Ui) {
        let members = self.room.members();
        let mut indirect = members.iter().filter(|m| matches!(m.link, Link::Relay(_)));
        let Some(first) = indirect.next() else {
            self.indirect = None;
            return;
        };
        let who = match indirect.count() {
            0 => first.name.clone(),
            more => format!("{} personas", more + 1),
        };
        // Todas empiezan indirectas, y las que pueden pasan a directas en un par de segundos.
        let since = *self.indirect.get_or_insert_with(Instant::now);
        if matches!(self.permit, Permit::Unknown) && since.elapsed() > Duration::from_secs(10) {
            self.permit = if firewall::blocks() { Permit::Missing } else { Permit::Settled };
        }
        if let Permit::Asking(answer) = &self.permit
            && let Ok(given) = answer.try_recv()
        {
            self.permit = if given { Permit::Given } else { Permit::Missing };
        }
        let (text, asks) = match self.permit {
            Permit::Unknown | Permit::Settled => return,
            Permit::Missing => (
                format!(
                    "Tu conexión con {who} es indirecta: llega más tarde y el video se corta. Puede ser porque \
                     el Firewall de Windows no deja entrar a Parlanda."
                ),
                true,
            ),
            Permit::Asking(_) => ("Windows te está pidiendo permiso para Parlanda.".to_owned(), false),
            Permit::Given => (
                format!("Parlanda ya tiene permiso. La conexión con {who} puede tardar un minuto en pasar a directa."),
                false,
            ),
        };
        let width = if asks { 136.0 } else { 28.0 };
        let (allow, close) = banner(ui, icon::WARNING, &text, width, |ui| {
            let hint = "Deja que tus amigos se conecten directo contigo. Windows te va a pedir que lo confirmes.";
            let allow = asks && primary(ui, "Permitir", true, 100.0).on_hover_text(hint).clicked();
            (allow, icon_button(ui, icon::REMOVE, "Cerrar aviso", "Cerrar aviso", 28.0).clicked())
        });
        ui.add_space(12.0);
        if close {
            self.permit = Permit::Settled;
        }
        if allow {
            let (tx, answer) = mpsc::channel();
            std::thread::spawn(move || {
                let result = firewall::allow();
                if let Err(e) = &result {
                    guard::log(&format!("firewall: {e:#}"));
                }
                let _ = tx.send(result.is_ok());
            });
            self.permit = Permit::Asking(answer);
        }
    }

    fn chat(&mut self, ui: &mut Ui) {
        let with = self.talking_to;
        let unread = self.room.with_chat(|lines| {
            let mut unread = Vec::new();
            for line in lines {
                line.unread &= line.with != with;
                if line.unread {
                    unread.push(line.with);
                }
                if let (Some(id), Some(name), false) = (line.with, &line.author, line.mine) {
                    self.private.entry(id).or_insert_with(|| name.clone());
                }
            }
            unread
        });
        if !self.private.is_empty() {
            self.chat_tabs(ui, &unread);
        }

        let (hint, enabled) = match with.map(|id| (id, self.room.members().into_iter().find(|m| m.id == id))) {
            None => ("Escribe a la sala".into(), true),
            Some((_, Some(m))) if m.link != Link::Lost => (format!("Escribe solo a {}", m.name), true),
            Some((_, Some(_))) => ("Reconectando…".into(), false),
            Some((_, None)) => ("Ya no está en la sala".into(), false),
        };
        Panel::bottom("escribir")
            .show_separator_line(false)
            .frame(Frame::new().inner_margin(Margin { top: 12, ..Margin::ZERO }))
            .show(ui, |ui| {
                let draft = self.drafts.entry(with).or_default();
                // Con un id propio, lo que aparece o se va arriba no le quita el foco a quien escribe.
                let id = egui::Id::new(("mensaje", with));
                let place = egui::UiBuilder::new().id(id).layout(Layout::right_to_left(Align::Min));
                let (response, send) = ui
                    .scope_builder(place, |ui| {
                        let send = ui.add_enabled_ui(enabled, |ui| icon_button(ui, icon::SEND, "Enviar", "Enviar", 40.0));
                        (field(ui, draft, &hint, MAX_CHAT, enabled), send.inner.clicked())
                    })
                    .inner;
                response.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, enabled, "Mensaje"));
                if std::mem::take(&mut self.focus_chat) {
                    response.request_focus();
                }
                if send || (response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))) {
                    let text = std::mem::take(draft);
                    match with {
                        Some(id) => self.room.say_to(id, &text),
                        None => self.room.say(&text),
                    }
                    response.request_focus();
                }
            });

        CentralPanel::no_frame().show(ui, |ui| {
            self.room.with_chat(|lines| {
                if with.is_none() && lines.iter().all(|line| line.author.is_none()) {
                    ui.label(weak("El chat no se guarda: se borra para todos cuando termina la sala."));
                }
                ScrollArea::vertical().id_salt(with).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let width = ui.available_width();
                    // Lo que se está seleccionando puede empezar más arriba de lo que se ve.
                    let selecting = ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection();
                    let mut previous = None;
                    for line in lines.iter_mut().filter(|line| line.with == with) {
                        // Mensajes seguidos de la misma persona comparten encabezado.
                        let key = line.author.as_ref().map(|author| (author, &line.time));
                        let heads = key != previous;
                        previous = key;
                        // De lo que no se ve alcanza con dejar su lugar: con 500 mensajes, dibujarlos
                        // todos costaba el triple que el resto de la ventana.
                        if let Some((_, height)) = line.drawn.filter(|(before, _)| *before == width && !selecting) {
                            let place = egui::Rect::from_min_size(ui.cursor().min, vec2(width, height));
                            if !ui.is_rect_visible(place) {
                                ui.allocate_space(place.size());
                                continue;
                            }
                        }
                        let shown = ui.scope(|ui| {
                            let Some(author) = &line.author else {
                                ui.add_space(8.0);
                                ui.label(weak(format!("{}  {}", line.text, line.time)));
                                return;
                            };
                            if heads {
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    ui.label(strong(author.as_str()).color(if line.mine { ACCENT } else { TEXT }));
                                    ui.label(weak(line.time.as_str()));
                                });
                            }
                            message(ui, &line.text);
                        });
                        line.drawn = Some((width, shown.response.rect.height()));
                    }
                });
            });
        });
    }

    /// El chat de la sala y los privados que haya, con una marca en los que tienen algo sin leer.
    fn chat_tabs(&mut self, ui: &mut Ui, unread: &[Option<EndpointId>]) {
        const LONGEST: usize = 14;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().button_padding = vec2(10.0, 5.0);
            let private = self.private.iter().map(|(id, name)| (Some(*id), name.as_str()));
            for (with, name) in [(None, "Sala")].into_iter().chain(private) {
                let new = unread.contains(&with);
                let mut text: String = name.chars().take(LONGEST).collect();
                if name.chars().count() > LONGEST {
                    text.push('…');
                }
                if new {
                    text.push_str(" •");
                }
                let text = RichText::new(text).color(if new { ACCENT } else { TEXT });
                let tab = ui.add(Button::selectable(self.talking_to == with, text));
                let spoken = format!("Chat: {name}{}", if new { ", sin leer" } else { "" });
                tab.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, self.talking_to == with, &spoken));
                if tab.clicked() {
                    self.talking_to = with;
                }
            }
        });
        if let Some(id) = self.talking_to
            && let Some(name) = self.private.get(&id)
        {
            let mut close = false;
            row(ui, 28.0, |ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let hint = "Cerrar y borrar este chat";
                    close = icon_button(ui, icon::REMOVE, hint, hint, 24.0).clicked();
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(weak(format!("Privado y temporal: solo {name} y tú"))).truncate());
                    });
                });
            });
            if close {
                self.private.remove(&id);
                self.drafts.remove(&Some(id));
                self.room.with_chat(|lines| lines.retain(|line| line.with != Some(id)));
                self.talking_to = None;
            }
        }
        ui.add_space(4.0);
    }
}

enum Action {
    Close,
    Full,
    /// Abrir la pizarra encima de la pantalla propia.
    Draw,
}

struct Shown {
    action: Option<Action>,
    response: Response,
    /// Dónde quedó la imagen.
    place: Option<egui::Rect>,
}

/// Una pantalla compartida con sus controles. La propia no trae `watching`: no se oye ni tiene volumen.
/// `pen` dice si se está dibujando encima, o `None` si no se puede: al dibujar los controles son otros y
/// el mouse no la mueve.
fn video(
    ui: &mut Ui,
    screen: &stream::Screen,
    watching: Option<&mut Watching>,
    member: Option<&Member>,
    picture: Option<(TextureId, Size)>,
    view: &mut View,
    pen: Option<bool>,
) -> Shown {
    let drawing = pen == Some(true);
    let mut action = None;
    let own = watching.is_none();
    let name = match member {
        Some(member) => member.name.as_str(),
        None => "Tu transmisión",
    };
    let roomy = ui.available_width() > 300.0;
    let header = |ui: &mut Ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close = if own { "Ocultar tu transmisión".into() } else { format!("Dejar de ver a {name}") };
            if icon_button(ui, icon::REMOVE, &close, &close, 32.0).clicked() {
                action = Some(Action::Close);
            }
            let (full, hint) = ("Pantalla completa", "Pantalla completa, también con doble clic. La rueda acerca.");
            if picture.is_some() && icon_button(ui, icon::FULL, full, hint, 32.0).clicked() {
                action = Some(Action::Full);
            }
            if own && picture.is_some() && pen == Some(false) {
                let (name, hint) = ("Dibujar sobre tu pantalla", "Dibujar sobre tu pantalla. Lo ven quienes la miran.");
                if icon_button(ui, icon::PEN, name, hint, 32.0).clicked() {
                    action = Some(Action::Draw);
                }
            }
            if let Some(watching) = watching {
                stream_sound(ui, watching, name, roomy);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.add(Label::new(strong(name)).truncate());
                let detail = match (member.map(|m| m.link), picture) {
                    (Some(Link::Lost), _) => RichText::new("Reconectando…").small().color(ACCENT),
                    (Some(Link::Relay(_)), _) => {
                        RichText::new("Sin conexión directa: se verá entrecortado").small().color(ACCENT)
                    }
                    (_, Some((_, size))) if roomy => weak(numbers(size, &screen.meter)),
                    _ => return,
                };
                ui.add(Label::new(detail).truncate());
            });
        });
    };
    if !drawing {
        row(ui, 32.0, header);
    }
    let sense = if drawing { Sense::drag() } else { Sense::click_and_drag() };
    let (area, response) = ui.allocate_exact_size(ui.available_size(), sense);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Image, true, if own { name.into() } else { format!("Ver pantalla de {name}") }));
    ui.painter().rect_filled(area, CornerRadius::same(8), Color32::BLACK);
    let place = match picture {
        Some(picture) => Some(picture_in(ui, area, &response, picture, view, !drawing)),
        None => {
            let failed = screen.failed.load(Relaxed);
            let text = if failed { "No se puede mostrar en este equipo" } else { "Esperando la imagen…" };
            ui.painter().text(area.center(), Align2::CENTER_CENTER, text, FontId::proportional(15.0), WEAK);
            None
        }
    };
    if response.double_clicked() && picture.is_some() {
        action = Some(Action::Full);
    }
    Shown { action, response, place }
}

/// El sonido de lo que comparte `name`, de derecha a izquierda.
fn stream_sound(ui: &mut Ui, watching: &mut Watching, name: &str, roomy: bool) {
    if roomy {
        ui.spacing_mut().slider_width = 90.0;
        let slider = slider(ui, Slider::new(&mut watching.volume, 0.0..=1.0));
        slider.widget_info(|| WidgetInfo::slider(true, watching.volume as f64, format!("Volumen de {name}")));
        if slider.changed() {
            watching.muted = false;
            watching.apply_volume();
        }
    }
    let (glyph, hint) = if watching.muted {
        (icon::SOUND_OFF, format!("Volver a oír la pantalla de {name}"))
    } else {
        (icon::SOUND, format!("Silenciar la pantalla de {name}"))
    };
    if icon_button(ui, glyph, &hint, &hint, 32.0).clicked() {
        watching.muted = !watching.muted;
        watching.apply_volume();
    }
}

/// Reparte `area` entre `count` videos de modo que se vean lo más grandes posible.
fn tiles(area: egui::Rect, count: usize) -> Vec<egui::Rect> {
    const GAP: f32 = 12.0;
    const HEADER: f32 = 38.0;
    let cell = |columns: usize| {
        let rows = count.div_ceil(columns);
        let share = |total: f32, parts: usize| (total - GAP * (parts - 1) as f32) / parts as f32;
        vec2(share(area.width(), columns), share(area.height(), rows))
    };
    let picture = |size: Vec2| (size.x / 16.0).min((size.y - HEADER) / 9.0);
    let columns = (1..=count.max(1)).max_by(|a, b| picture(cell(*a)).total_cmp(&picture(cell(*b)))).unwrap_or(1);
    let size = cell(columns);
    (0..count)
        .map(|i| {
            let at = vec2((i % columns) as f32 * (size.x + GAP), (i / columns) as f32 * (size.y + GAP));
            egui::Rect::from_min_size(area.min + at, size)
        })
        .collect()
}

/// Dispositivos de sonido que hay para elegir.
struct Devices {
    mics: Vec<Device>,
    speakers: Vec<Device>,
}

impl Devices {
    fn load() -> Self {
        Self { mics: devices(Direction::Capture), speakers: devices(Direction::Render) }
    }

    /// Devuelve si cambiaron el micrófono y si cambiaron la salida.
    fn pickers(&mut self, ui: &mut Ui, config: &mut Config) -> (bool, bool) {
        let mic = device_picker(ui, "Micrófono", &mut config.mic, &self.mics);
        let speaker = device_picker(ui, "Salida de sonido", &mut config.speaker, &self.speakers);
        if mic.0 || speaker.0 {
            *self = Self::load(); // Al desplegar, por si enchufaron algo.
        }
        (mic.1, speaker.1)
    }
}

/// Devuelve si lo desplegaron y si eligieron otro.
fn device_picker(ui: &mut Ui, label: &str, chosen: &mut Option<String>, list: &[Device]) -> (bool, bool) {
    let before = chosen.clone();
    let usual = "Predeterminado";
    let current = match chosen {
        None => usual,
        Some(id) => list.iter().find(|d| d.id == *id).map_or("Desconectado, se usa otro", |d| &d.name),
    };
    let opened = combo(ui, label, current, |ui| {
        ui.selectable_value(chosen, None, usual);
        for device in list {
            ui.selectable_value(chosen, Some(device.id.clone()), &device.name);
        }
    });
    (opened, *chosen != before)
}

/// `own` es el programa de la ventana elegida, si es una ventana.
fn sound_picker(ui: &mut Ui, sound: &mut Sound, own: Option<u32>, apps: &[(u32, String)]) {
    const ALL: &str = "Todo el equipo, sin las voces de la sala";
    const OWN: &str = "Solo el de esa ventana";
    const OFF: &str = "Sin sonido";
    let only = |name: &str| format!("Solo {name}");
    let current = match *sound {
        Sound::Off => OFF.into(),
        Sound::All => ALL.into(),
        Sound::App(process) if own == Some(process) => OWN.into(),
        Sound::App(process) => apps.iter().find(|(p, _)| *p == process).map_or(OWN.into(), |(_, name)| only(name)),
    };
    combo(ui, "Sonido de la transmisión", &current, |ui| {
        if let Some(process) = own {
            ui.selectable_value(sound, Sound::App(process), OWN);
        }
        ui.selectable_value(sound, Sound::All, ALL);
        for (process, name) in apps.iter().filter(|(process, _)| own != Some(*process)) {
            ui.selectable_value(sound, Sound::App(*process), only(name));
        }
        ui.selectable_value(sound, Sound::Off, OFF);
    });
}

/// Lista desplegable con su rótulo. Devuelve si la acaban de tocar.
fn combo(ui: &mut Ui, label: &str, current: &str, options: impl FnOnce(&mut Ui)) -> bool {
    let caption = ui.label(strong(label));
    let combo = ComboBox::from_id_salt(label).selected_text(current).width(ui.available_width()).truncate();
    let response = combo.show_ui(ui, options).response.labelled_by(caption.id);
    ui.add_space(8.0);
    response.clicked()
}

fn numbers(size: Size, meter: &Meter) -> String {
    if meter.fps.load(Relaxed) == 0 {
        return format!("{}×{}", size.0, size.1); // Recién empieza, o nadie mira.
    }
    let rate = format!("{:.1}", meter.kbps.load(Relaxed) as f32 / 1000.0).replace('.', ",");
    format!("{}×{}, {} FPS, {rate} Mbps", size.0, size.1, meter.fps.load(Relaxed))
}

/// Qué parte de un video se ve.
#[derive(Clone, Copy, PartialEq, Debug)]
struct View {
    zoom: f32,
    /// En fracciones de la imagen.
    center: Vec2,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, center: Vec2::splat(0.5) }
    }
}

impl View {
    const MAX: f32 = 8.0;

    fn visible(&self) -> egui::Rect {
        egui::Rect::from_center_size(self.center.to_pos2(), Vec2::splat(1.0 / self.zoom))
    }

    /// Acerca o aleja sin mover lo que está en `at`, en fracciones de lo que se ve.
    fn zoom_by(&mut self, factor: f32, at: Vec2) {
        let before = self.visible();
        let fixed = before.min.to_vec2() + at * before.size();
        self.zoom = (self.zoom * factor).clamp(1.0, Self::MAX);
        self.go_to(fixed + (Vec2::splat(0.5) - at) / self.zoom);
    }

    fn go_to(&mut self, center: Vec2) {
        let edge = 0.5 / self.zoom;
        self.center = center.clamp(Vec2::splat(edge), Vec2::splat(1.0 - edge));
    }
}

/// Dibuja un video. La rueda lo acerca, arrastrar lo mueve si `moves`, y un recuadro muestra dónde se
/// está. Devuelve el lugar que ocupa.
fn picture_in(
    ui: &Ui,
    area: egui::Rect,
    response: &Response,
    (texture, size): (TextureId, Size),
    view: &mut View,
    moves: bool,
) -> egui::Rect {
    let size = vec2(size.0 as f32, size.1 as f32);
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let place = egui::Rect::from_center_size(area.center(), size * scale);

    if let Some(pointer) = response.hover_pos() {
        // La rueda tal cual, sin el deslizamiento suavizado de egui.
        let turns: f32 = ui.input(|i| {
            let turn = |event: &egui::Event| match event {
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => delta.y / 50.0,
                egui::Event::MouseWheel { delta, .. } => delta.y,
                _ => 0.0,
            };
            i.events.iter().map(turn).sum()
        });
        if turns != 0.0 {
            let at = (pointer - place.min) / place.size();
            view.zoom_by(1.25f32.powf(turns), at.clamp(Vec2::ZERO, Vec2::splat(1.0)));
        }
    }
    if moves && response.dragged() {
        view.go_to(view.center - response.drag_delta() / place.size() / view.zoom);
    }

    let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    let painter = ui.painter();
    painter.image(texture, place, view.visible(), Color32::WHITE);
    if view.zoom > 1.0 {
        let width = (area.width() * 0.22).clamp(90.0, 280.0);
        let small = vec2(width, width * size.y / size.x);
        let map = egui::Rect::from_min_size(area.max - small - Vec2::splat(12.0), small);
        painter.rect_filled(map.expand(2.0), CornerRadius::same(2), BACK);
        painter.image(texture, map, whole, Color32::from_gray(150));
        let seen = view.visible();
        let corner = |p: egui::Pos2| map.min + p.to_vec2() * map.size();
        let seen = egui::Rect::from_min_max(corner(seen.min), corner(seen.max));
        painter.image(texture, seen, view.visible(), Color32::WHITE);
        painter.rect_stroke(seen, CornerRadius::ZERO, Stroke::new(2.0, ACCENT), egui::StrokeKind::Outside);
        let text = format!("{:.1}×", view.zoom).replace('.', ",");
        let at = map.left_top() - vec2(0.0, 6.0);
        let label = painter.layout_no_wrap(text, semibold(13.0), TEXT);
        let back = egui::Rect::from_min_size(at - vec2(2.0, label.size().y + 2.0), label.size() + vec2(12.0, 4.0));
        painter.rect_filled(back, CornerRadius::same(4), BACK);
        painter.galley(back.min + vec2(6.0, 2.0), label, TEXT);
    }
    place
}

/// Alto de los botones de la barra de abajo.
const BAR: f32 = 54.0;
/// Desde qué ancho entran las personas, el video y el chat a la vez.
const THREE_ZONES: f32 = 900.0;

/// Quién oye lo que se dice ahora, con el detalle y el color.
fn who_hears(room: &Room, keys: &Keys) -> (String, String, Color32) {
    if room.deafened.load(Relaxed) {
        return ("Nadie te oye".into(), "Tampoco oyes a los demás".into(), DANGER);
    }
    if room.is_silenced() {
        return ("Nadie te oye".into(), "Un admin te silenció".into(), DANGER);
    }
    if room.muted.load(Relaxed) {
        return ("Nadie te oye".into(), "Micrófono silenciado".into(), DANGER);
    }
    let members = room.members();
    if members.is_empty() {
        return ("No hay nadie más".into(), "Te oirán cuando entren".into(), TEXT);
    }
    let whispered = room.whispered();
    let here = whispered.iter().filter(|(id, _)| members.iter().any(|m| m.id == **id));
    let here: Vec<_> = here.map(|(_, name)| name.as_str()).collect();
    let (who, others) = match here[..] {
        [] => ("No te oye nadie".into(), "A quien le hablabas en privado ya no está".into()),
        [one] => (format!("Solo te oye {one}"), "Los demás no te oyen".into()),
        _ => (format!("Solo te oyen {} personas", here.len()), here.join(", ")),
    };
    let (talk, whisper) = (room.mic.talk.load(Relaxed), room.mic.whisper.load(Relaxed));
    let open = talk || whisper || !room.mic.by_key.load(Relaxed);
    if open && room.whispering_to().is_some() {
        return (who, others, ACCENT);
    }
    let key = keys.whisper.as_ref().or(keys.talk.as_ref()).filter(|_| !whispered.is_empty());
    let aside = key.map(|key| match here[..] {
        [] => format!("Con {} no te oye nadie", key.name()),
        [one] => format!("Con {} solo te oye {one}", key.name()),
        _ => format!("Con {} solo te oyen {}", key.name(), here.join(", ")),
    });
    match (&keys.talk, room.speaking.load(Relaxed)) {
        (Some(key), _) if !open => {
            ("Nadie te oye".into(), aside.unwrap_or(format!("Aprieta {} para hablar", key.name())), TEXT)
        }
        (_, true) => ("Te oyen todos".into(), aside.unwrap_or("Estás hablando".into()), LIVE),
        _ => ("Te oyen todos".into(), aside.unwrap_or("Micrófono abierto".into()), TEXT),
    }
}

/// Fondo y color de lo que está apagado, y de lo que está abierto.
type Look = (Color32, Color32);
const OFF: Look = (DANGER_BACK, DANGER);
const ON: Look = (ACCENT_BACK, ACCENT);

/// Un botón de la barra, con sus renglones centrados.
fn bar_button(ui: &mut Ui, place: egui::Rect, lines: &[(&str, f32)], name: &str, look: Option<Look>) -> Response {
    let mut button = Button::new("");
    if let Some((fill, _)) = look {
        button = button.fill(fill);
    }
    let response = ui.put(place, button);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, response.enabled(), name));
    let color = if response.enabled() { look.map_or(TEXT, |(_, color)| color) } else { WEAK };
    let height = |size: f32| size * 1.4;
    let mut y = place.center().y - lines.iter().map(|(_, size)| height(*size)).sum::<f32>() / 2.0;
    for (text, size) in lines {
        let at = egui::pos2(place.center().x, y + height(*size) / 2.0);
        ui.painter().text(at, Align2::CENTER_CENTER, text, FontId::proportional(*size), color);
        y += height(*size);
    }
    let said = lines.iter().map(|(text, _)| *text).collect::<Vec<_>>().join(" ");
    if said == name { response } else { response.on_hover_text(name) }
}

/// La fila de una persona. `screen` es su transmisión: si se puede ver, o si ya se está viendo.
#[derive(Default)]
struct Person<'a> {
    name: &'a str,
    status: &'a str,
    color: Color32,
    speaking: bool,
    /// El icono de lo que tiene apagado.
    off: Option<&'static str>,
    screen: Option<bool>,
    /// Lo que transmite es su cámara.
    camera: bool,
    admin: bool,
    /// Si se ve lo que se puede hacer, o `None` si no hay nada.
    open: Option<bool>,
    marked: bool,
    hand: bool,
    photo: Option<TextureId>,
}

#[derive(Default)]
struct Done {
    watch: bool,
    toggle: bool,
}

impl Person<'_> {
    const HEIGHT: f32 = 46.0;

    fn show(&self, ui: &mut Ui, id: Feed) -> Done {
        let mut done = Done::default();
        let sense = if self.open.is_some() { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), Self::HEIGHT), sense);
        let kind = if self.open.is_some() { WidgetType::Button } else { WidgetType::Label };
        let admin = if self.admin { ", admin" } else { "" };
        response.widget_info(|| WidgetInfo::labeled(kind, true, format!("{}{admin}, {}", self.name, self.status)));
        // El clic derecho abre lo que se puede hacer, como en cualquier lista de Windows.
        done.toggle = response.clicked() || response.secondary_clicked();
        // En una clase de 50 casi todos quedan fuera de la lista: no se dibujan.
        if !ui.is_rect_visible(rect) && self.screen != Some(true) {
            return done;
        }

        let painter = ui.painter_at(rect);
        let fill = match () {
            _ if self.marked => ACCENT_BACK,
            _ if self.open.is_some() && response.hovered() => HOVER,
            _ => Color32::TRANSPARENT,
        };
        let border = if response.has_focus() { Stroke::new(1.5, ACCENT) } else { Stroke::NONE };
        painter.rect(rect, CornerRadius::same(8), fill, border, egui::StrokeKind::Inside);
        let center = egui::pos2(rect.left() + 25.0, rect.center().y);
        if self.open.is_some() {
            avatar(&painter, center, 16.0, self.name, self.photo);
        } else {
            painter.circle_filled(center, 16.0, RAISED);
            let glyph = if self.camera { icon::VIDEO } else { icon::SCREEN };
            painter.text(center, Align2::CENTER_CENTER, glyph, FontId::proportional(14.0), LIVE);
        }
        if self.speaking {
            painter.circle_stroke(center, 19.0, Stroke::new(2.0, if self.color == ACCENT { ACCENT } else { LIVE }));
        }

        let mut right = rect.right() - 8.0;
        if let Some(open) = self.open {
            let glyph = if open { icon::SHUT } else { icon::OPEN };
            painter.text(egui::pos2(right, center.y), Align2::RIGHT_CENTER, glyph, FontId::proportional(10.0), WEAK);
            right -= 18.0;
        }
        if let Some(can_watch) = self.screen {
            let size = vec2(48.0, 28.0);
            let place = egui::Rect::from_min_size(egui::pos2(right - size.x, center.y - size.y / 2.0), size);
            right = place.left() - 8.0;
            if can_watch {
                ui.scope_builder(egui::UiBuilder::new().max_rect(place).id_salt(id), |ui| {
                    let button = tight(ui, Button::new(RichText::new("Ver").color(LIVE)), size);
                    let own = self.open.is_none();
                    let name = match (own, self.camera) {
                        (true, true) => "Ver tu cámara".into(),
                        (true, false) => "Ver tu transmisión".into(),
                        (false, true) => format!("Ver la cámara de {}", self.name),
                        (false, false) => format!("Ver la pantalla de {}", self.name),
                    };
                    button.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &name));
                    done.watch = button.clicked();
                });
            } else {
                painter.text(place.center(), Align2::CENTER_CENTER, "Viendo", FontId::proportional(13.0), LIVE);
            }
        }
        if let Some(glyph) = self.off {
            painter.text(egui::pos2(right, center.y), Align2::RIGHT_CENTER, glyph, FontId::proportional(15.0), if self.color == DANGER { DANGER } else { WEAK });
            right -= 22.0;
        }
        if self.hand {
            painter.text(egui::pos2(right, center.y), Align2::RIGHT_CENTER, icon::HAND, FontId::proportional(16.0), ACCENT);
            right -= 22.0;
        }
        let left = center.x + 27.0;
        let line = |text: &str, font: FontId, color: Color32, room: f32| {
            let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(right - left - room);
            painter.layout_job(job)
        };
        let admin = self.admin.then(|| line("Admin", FontId::proportional(12.0), ACCENT, 0.0));
        let room = admin.as_ref().map_or(0.0, |text| text.size().x + 6.0);
        let name = line(self.name, semibold(15.0), TEXT, room);
        let status = line(self.status, FontId::proportional(13.0), self.color, 0.0);
        let top = center.y - (name.size().y + status.size().y) / 2.0;
        let below = top + name.size().y;
        if let Some(admin) = admin {
            let at = egui::pos2(left + name.size().x + 6.0, below - admin.size().y - 1.0);
            painter.galley(at, admin, ACCENT);
        }
        painter.galley(egui::pos2(left, top), name, TEXT);
        painter.galley(egui::pos2(left, below), status, self.color);
        ui.advance_cursor_after_rect(rect); // El botón de adentro no cuenta para acomodar la siguiente.
        done
    }
}

/// La foto en un círculo, o la inicial si no hay.
fn avatar(painter: &egui::Painter, center: egui::Pos2, radius: f32, name: &str, photo: Option<TextureId>) {
    if let Some(photo) = photo {
        let place = egui::Rect::from_center_size(center, Vec2::splat(radius * 2.0));
        let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        let circle = egui::epaint::RectShape::filled(place, CornerRadius::same(radius as u8), Color32::WHITE);
        painter.add(circle.with_texture(photo, whole));
        return;
    }
    painter.circle_filled(center, radius, avatar_color(name));
    let initial = name.chars().next().unwrap_or('?').to_uppercase().to_string();
    painter.text(center, Align2::CENTER_CENTER, initial, semibold(radius * 0.9), BACK);
}

/// Un control deslizante con el carril visible y lo recorrido en ámbar.
fn slider(ui: &mut Ui, slider: Slider) -> Response {
    ui.scope(|ui| {
        ui.visuals_mut().widgets.inactive.bg_fill = TRACK;
        ui.visuals_mut().selection.bg_fill = ACCENT;
        ui.add(slider.show_value(false).trailing_fill(true))
    })
    .inner
}

/// Un color fijo por nombre, todos con contraste suficiente para la inicial oscura.
fn avatar_color(name: &str) -> Color32 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    let hue = (hasher.finish() % 360) as f32 / 360.0;
    egui::ecolor::Hsva::new(hue, 0.38, 0.82, 1.0).into()
}

/// Fila de altura fija con todo centrado, aunque lo primero sea más bajo que el resto.
fn row(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui)) {
    let size = vec2(ui.available_width(), height);
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), add);
}

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

fn title(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(semibold(size)).color(TEXT)
}

fn strong(text: impl Into<String>) -> RichText {
    title(text, 15.0)
}

/// Un mensaje del chat, con sus links listos para tocar.
fn message(ui: &mut Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (part, url) in links::split(text) {
            match url {
                None => ui.label(part),
                Some(url) => {
                    let link = ui.hyperlink_to(RichText::new(part).underline(), url);
                    // egui lo anuncia como texto común, porque se puede seleccionar.
                    ui.ctx().accesskit_node_builder(link.id, |node| node.set_role(egui::accesskit::Role::Link));
                    link
                }
            };
        }
    });
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(WEAK)
}

fn field(ui: &mut Ui, text: &mut String, hint: &str, limit: usize, enabled: bool) -> Response {
    let edit = TextEdit::singleline(text)
        .hint_text(RichText::new(hint).color(WEAK))
        .margin(Margin::symmetric(12, 10))
        .desired_width(ui.available_width())
        .char_limit(limit);
    let response = ui.add_enabled(enabled, edit);
    paste_menu(&response);
    response
}

/// Clic derecho en un campo de texto. Devuelve si eligieron pegar, y lo pegado llega enseguida.
fn paste_menu(edit: &Response) -> bool {
    let mut paste = false;
    edit.context_menu(|ui| paste = ui.button("Pegar").clicked());
    if paste {
        edit.request_focus();
        edit.ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
    paste
}

/// Un aviso, con lo que se pueda hacer al respecto a la derecha, que ocupa `width`.
fn banner<R>(ui: &mut Ui, glyph: &str, text: &str, width: f32, action: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .fill(RAISED)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(glyph).color(ACCENT).size(16.0));
                let taken = if width > 0.0 { width + ui.spacing().item_spacing.x } else { 0.0 };
                let room = ui.available_width() - taken;
                ui.vertical(|ui| {
                    ui.set_width(room);
                    ui.add(Label::new(text).wrap());
                });
                action(ui)
            })
            .inner
        })
        .inner
}

/// Muestra el aviso, si hay, hasta que lo cierren.
fn show_note(ui: &mut Ui, note: &mut Option<Note>) -> bool {
    let Some(Note { glyph, text }) = note else { return false };
    if banner(ui, glyph, text, 28.0, |ui| icon_button(ui, icon::REMOVE, "Cerrar aviso", "Cerrar aviso", 28.0).clicked()) {
        *note = None;
    }
    true
}

fn primary(ui: &mut Ui, text: &str, enabled: bool, width: f32) -> Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        // Sin poder usarse no lleva el ámbar: no compite con lo que sí se puede tocar.
        if enabled {
            for (state, fill) in [
                (&mut widgets.inactive, ACCENT),
                (&mut widgets.hovered, ACCENT_HOVER),
                (&mut widgets.active, ACCENT_HOVER),
            ] {
                state.weak_bg_fill = fill;
                state.fg_stroke.color = ON_ACCENT;
            }
        }
        widgets.active.bg_stroke = Stroke::new(2.0, TEXT);
        let label = RichText::new(text).font(semibold(15.0));
        ui.add_enabled_ui(enabled, |ui| ui.add_sized(vec2(width, 40.0), Button::new(label))).inner
    })
    .inner
}

/// Elegir una entre pocas opciones, cada una con su nombre y algo más corto debajo. Devuelve si cambió.
fn segmented<T: PartialEq + Copy>(ui: &mut Ui, chosen: &mut T, options: &[(T, &str, &str)]) -> bool {
    const PAD: f32 = 4.0;
    let count = options.len() as f32;
    let widest = (ui.available_width() - PAD * 2.0) / count;
    let line = |ui: &Ui, text: &str, font: FontId, width: f32| {
        let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        ui.painter().layout_job(job)
    };
    let lines: Vec<_> = options
        .iter()
        .map(|(_, name, more)| {
            let name = line(ui, name, FontId::proportional(15.0), widest - 8.0);
            let more = (!more.is_empty()).then(|| line(ui, more, FontId::proportional(13.0), widest - 8.0));
            (name, more)
        })
        .collect();
    let needed = lines.iter().flat_map(|(name, more)| [Some(name), more.as_ref()]).flatten().map(|text| text.size().x);
    let width = (needed.fold(0.0, f32::max) + 32.0).min(widest);
    let height = if lines.iter().any(|(_, more)| more.is_some()) { 52.0 } else { 36.0 };
    let (whole, place) = ui.allocate_exact_size(vec2(width * count + PAD * 2.0, height), Sense::hover());
    ui.painter().rect(whole, CornerRadius::same(8), FIELD, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let mut changed = false;
    for (i, ((value, name, more), (top, below))) in options.iter().zip(lines).enumerate() {
        let corner = whole.min + vec2(PAD + i as f32 * width, PAD);
        let part = egui::Rect::from_min_size(corner, vec2(width, height - PAD * 2.0));
        let response = ui.interact(part, place.id.with(i), Sense::click());
        if response.clicked() && *chosen != *value {
            *chosen = *value;
            changed = true;
        }
        let on = *chosen == *value;
        let spoken = if more.is_empty() { (*name).to_owned() } else { format!("{name}, {more}") };
        response.widget_info(|| WidgetInfo::selected(WidgetType::RadioButton, ui.is_enabled(), on, &spoken));
        let fill = match () {
            _ if on => ACCENT_BACK,
            _ if response.is_pointer_button_down_on() => PRESS,
            _ if response.hovered() => HOVER,
            _ => Color32::TRANSPARENT,
        };
        let edge = if response.has_focus() { Stroke::new(1.5, ACCENT) } else { Stroke::NONE };
        // El radio de adentro es el de afuera menos la separación: las dos curvas van parejas.
        ui.painter().rect(part, CornerRadius::same(4), fill, edge, egui::StrokeKind::Inside);
        let tall = top.size().y + below.as_ref().map_or(0.0, |text| text.size().y);
        let at = egui::pos2(part.center().x, part.center().y - tall / 2.0);
        let under = at.y + top.size().y;
        ui.painter().galley(at - vec2(top.size().x / 2.0, 0.0), top, if on { ACCENT } else { TEXT });
        if let Some(below) = below {
            ui.painter().galley(egui::pos2(at.x - below.size().x / 2.0, under), below, WEAK);
        }
    }
    changed
}

fn icon_button(ui: &mut Ui, glyph: &str, name: &str, hint: &str, size: f32) -> Response {
    let button = Button::new(RichText::new(glyph).size(size * 0.45));
    let response = square(ui, button, size);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, name));
    response.on_hover_text(hint)
}

/// Nombre de ancho fijo, para que lo que sigue quede en columna.
fn row_label(ui: &mut Ui, width: f32, text: &str) {
    let size = vec2(width, ui.available_height());
    ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(width);
        ui.label(text);
    });
}

/// Desde qué volumen se abre el micrófono, con lo que capta en este momento. Devuelve si lo cambiaron.
fn threshold(ui: &mut Ui, chosen: &mut Option<i32>, level: i32) -> bool {
    const LOUDEST: i32 = -10;
    ui.ctx().request_repaint_after(Duration::from_millis(33));
    let mut value = chosen.unwrap_or(SILENCE);
    ui.add_space(8.0);
    let width = ui.available_width();
    let (bar, _) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    ui.spacing_mut().slider_width = width;
    let slider = ui.add(Slider::new(&mut value, SILENCE..=LOUDEST).show_value(false));
    slider.widget_info(|| WidgetInfo::slider(true, value as f64, "Volumen desde el que se abre el micrófono"));

    // La barra va de punta a punta del recorrido del control, para que las dos marcas coincidan.
    let bar = bar.shrink2(vec2(slider.rect.height() / 2.5 * 0.75, 1.0));
    let at = |db: i32| bar.left() + bar.width() * ((db - SILENCE) as f32 / (LOUDEST - SILENCE) as f32).clamp(0.0, 1.0);
    ui.painter().rect_filled(bar, CornerRadius::same(4), FIELD);
    let heard = egui::Rect::from_min_max(bar.min, egui::pos2(at(level), bar.bottom()));
    ui.painter().rect_filled(heard, CornerRadius::same(4), if level >= value { LIVE } else { WEAK });
    ui.label(weak(if value == SILENCE {
        "Siempre abierto. Si se cuela el teclado, sube el control hasta que solo tu voz ponga la barra en verde."
    } else {
        "Se oye cuando la barra está en verde. Tiene que pasar al hablar normal, y no con el teclado."
    }));
    if slider.changed() {
        *chosen = (value != SILENCE).then_some(value);
    }
    slider.changed()
}

fn square(ui: &mut Ui, button: Button, size: f32) -> Response {
    tight(ui, button, Vec2::splat(size))
}

/// Botón de tamaño exacto, sin que el margen interior lo agrande.
fn tight(ui: &mut Ui, button: Button, size: Vec2) -> Response {
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::ZERO;
        ui.add_sized(size, button)
    })
    .inner
}

pub fn style(ctx: &egui::Context) {
    // Segoe UI ya está en Windows; las fuentes de egui quedan de respaldo.
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let folder = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\";
    let mut load = |file: &str| -> Option<String> {
        let data = std::fs::read(folder.clone() + file).ok()?;
        fonts.font_data.insert(file.into(), Arc::new(FontData::from_owned(data)));
        Some(file.into())
    };
    let [regular, bold, symbols, code] =
        ["segoeui.ttf", "seguisb.ttf", "seguisym.ttf", "consola.ttf"].map(&mut load);
    let icons = String::from("iconos");
    fonts.font_data.insert(icons.clone(), Arc::new(FontData::from_static(include_bytes!("../assets/iconos.ttf"))));
    let family = |first: Option<String>| -> Vec<String> {
        first.into_iter().chain([icons.clone()]).chain(fallback.clone()).chain(symbols.clone()).collect()
    };
    fonts.families.insert(FontFamily::Proportional, family(regular));
    fonts.families.insert(FontFamily::Name("semibold".into()), family(bold));
    fonts.families.entry(FontFamily::Monospace).or_default().splice(0..0, code);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.0;
        style.always_scroll_the_only_direction = true;
        style.scroll_animation = egui::style::ScrollAnimation::none();
        style.text_styles = [
            (TextStyle::Heading, semibold(20.0)),
            (TextStyle::Body, FontId::proportional(15.0)),
            (TextStyle::Button, FontId::proportional(15.0)),
            (TextStyle::Small, FontId::proportional(13.0)),
            (TextStyle::Monospace, FontId::monospace(15.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(14.0, 8.0);
        style.spacing.icon_width = 18.0;
        style.spacing.icon_spacing = 8.0;
        style.spacing.icon_width_inner = 10.0;

        let visuals = &mut style.visuals;
        visuals.text_cursor.blink = false;
        visuals.panel_fill = Color32::TRANSPARENT; // El fondo lo pone `backdrop`.
        visuals.window_fill = SOLID;
        visuals.window_stroke = Stroke::new(1.0, LINE);
        visuals.extreme_bg_color = FIELD;
        visuals.weak_text_color = Some(WEAK);
        visuals.hyperlink_color = ACCENT;
        visuals.selection.bg_fill = Color32::from_rgb(0x6B, 0x4E, 0x1E);
        visuals.selection.stroke = Stroke::new(1.5, ACCENT);
        let radius = CornerRadius::same(8);
        let widgets = &mut visuals.widgets;
        for (state, fill, stroke) in [
            (&mut widgets.noninteractive, SIDE, Stroke::new(1.0, LINE)),
            (&mut widgets.inactive, RAISED, Stroke::new(1.0, LINE)),
            (&mut widgets.hovered, HOVER, Stroke::new(1.0, PRESS)),
            // También es el estado con foco de teclado.
            (&mut widgets.active, PRESS, Stroke::new(1.5, ACCENT)),
            (&mut widgets.open, HOVER, Stroke::new(1.0, PRESS)),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = stroke;
            state.fg_stroke = Stroke::new(1.5, TEXT);
            state.corner_radius = radius;
            state.expansion = 0.0;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_share_the_space() {
        let area = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), vec2(1200.0, 700.0));
        for (count, columns) in [(1, 1), (2, 2), (3, 2), (4, 2), (5, 3)] {
            let tiles = tiles(area, count);
            assert_eq!(tiles.len(), count);
            let top = tiles.iter().filter(|t| t.top() == tiles[0].top()).count();
            assert_eq!(top, columns, "{count} videos");
            for (i, tile) in tiles.iter().enumerate() {
                assert!(area.expand(0.01).contains_rect(*tile));
                assert!(tiles[..i].iter().all(|other| !other.intersects(*tile)), "se pisan");
            }
        }
        let tall = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(500.0, 900.0));
        let tiles = tiles(tall, 2);
        assert!(tiles[1].top() > tiles[0].bottom(), "en vertical van apilados");
    }

    #[test]
    fn zoom_keeps_what_is_under_the_pointer() {
        let mut view = View::default();
        let at = vec2(0.8, 0.3);
        let under = |view: &View| view.visible().min.to_vec2() + at * view.visible().size();
        let before = under(&view);
        for _ in 0..5 {
            view.zoom_by(1.25, at);
            assert!((under(&view) - before).length() < 1e-4);
        }
        assert!(view.zoom > 3.0);
        view.zoom_by(100.0, at);
        assert_eq!(view.zoom, View::MAX);
        view.go_to(vec2(5.0, -5.0));
        let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        assert!(whole.expand(1e-4).contains_rect(view.visible()), "no se sale de la imagen");
        view.zoom_by(0.001, at);
        assert_eq!(view, View::default(), "al alejar del todo vuelve al inicio");
    }

    async fn room(name: &str) -> (Arc<Room>, Net) {
        let net = Net::Local(iroh::address_lookup::memory::MemoryLookup::new());
        let room = Room::create(Kind::Room, "", code::generate(), name, net.clone(), Arc::new(|| {})).await.unwrap();
        while room.entry() != Entry::Open {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (room, net)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn it_always_says_who_hears() {
        let (ana, net) = room("Ana").await;
        let mut keys = Keys::default();
        let says = |keys: &Keys, who: &str, detail: &str| {
            let (now, more, _) = who_hears(&ana, keys);
            assert_eq!((now.as_str(), more.as_str()), (who, detail));
        };
        says(&keys, "No hay nadie más", "Te oirán cuando entren");
        let join = |name: &'static str| Room::join(ana.code.clone(), name, net.clone(), Arc::new(|| {}));
        let (beto, caro) = (join("Beto").await.unwrap(), join("Caro").await.unwrap());
        while ana.members().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        says(&keys, "Te oyen todos", "Micrófono abierto");
        ana.toggle_whisper(beto.id(), "Beto");
        says(&keys, "Solo te oye Beto", "Los demás no te oyen");
        ana.toggle_whisper(caro.id(), "Caro");
        assert_eq!(who_hears(&ana, &keys).0, "Solo te oyen 2 personas");
        ana.toggle_whisper(caro.id(), "Caro");

        // Con tecla para susurrar, el resto oye mientras no se la aprieta.
        keys.whisper = serde_json::from_str("[119]").unwrap(); // F8
        ana.mic.whisper_by_key.store(true, Relaxed);
        says(&keys, "Te oyen todos", "Con F8 solo te oye Beto");
        ana.mic.whisper.store(true, Relaxed);
        says(&keys, "Solo te oye Beto", "Los demás no te oyen");
        ana.mic.whisper.store(false, Relaxed);
        ana.stop_whispering();

        // Con tecla para hablar, no oye nadie mientras no se la aprieta.
        keys.talk = serde_json::from_str("[120]").unwrap(); // F9
        ana.mic.by_key.store(true, Relaxed);
        says(&keys, "Nadie te oye", "Aprieta F9 para hablar");
        ana.mic.talk.store(true, Relaxed);
        says(&keys, "Te oyen todos", "Micrófono abierto");

        ana.toggle_whisper(beto.id(), "Beto");
        ana.mic.whisper.store(true, Relaxed);
        beto.leave().await;
        while ana.members().len() > 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        says(&keys, "No te oye nadie", "A quien le hablabas en privado ya no está");
        ana.set_muted(true);
        says(&keys, "Nadie te oye", "Micrófono silenciado");
    }

    /// Los nombres de lo que hay a la vista, con su lugar.
    fn labels(update: Option<egui::accesskit::TreeUpdate>) -> Vec<(String, egui::Rect)> {
        let place = |b: egui::accesskit::Rect| {
            egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
        };
        let nodes = update.map(|update| update.nodes).unwrap_or_default();
        nodes.iter().filter_map(|(_, n)| Some((n.label().or(n.value())?.to_owned(), place(n.bounds()?)))).collect()
    }

    /// Estos tres dibujos son simétricos: lo pintado tiene que quedar en el medio del botón.
    #[test]
    fn icons_are_centered_in_their_buttons() {
        for zoom in [1.0, 1.25, 1.5, 2.0] {
            let ctx = egui::Context::default();
            style(&ctx);
            ctx.set_pixels_per_point(zoom);
            for (glyph, size) in [icon::REMOVE, icon::MAXIMIZE, icon::MINIMIZE].into_iter().flat_map(|g| [(g, 24.0), (g, 32.0), (g, 40.0)]) {
                let mut button = egui::Rect::NOTHING;
                let mut frame = || ctx.run_ui(Default::default(), |ui| button = icon_button(ui, glyph, "x", "x", size).rect);
                frame();
                let output = frame();
                let ink = output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(text) => Some(text.galley.mesh_bounds.translate(text.pos.to_vec2())),
                    _ => None,
                });
                let off = ink.expect("sin ícono").center() - button.center();
                assert!(off.abs().max_elem() * zoom <= 1.0, "{glyph:?} de {size} a {zoom}: corrido {off:?}");
            }
        }
    }

    #[test]
    fn right_click_pastes() {
        let ctx = egui::Context::default();
        style(&ctx);
        ctx.enable_accesskit();
        let (mut text, mut edit, mut time) = (String::from("Ana"), egui::Rect::NOTHING, 0.0);
        let mut frame = |events: Vec<egui::Event>| {
            time += 0.05;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 400.0)));
            let input = egui::RawInput { screen_rect, time: Some(time), events, ..Default::default() };
            let output = ctx.run_ui(input, |ui| edit = field(ui, &mut text, "", MAX_NAME, true).rect);
            let asked = |v: &egui::ViewportOutput| v.commands.contains(&egui::ViewportCommand::RequestPaste);
            let asked = output.viewport_output.values().any(asked);
            (asked, labels(output.platform_output.accesskit_update), edit.center(), text.clone())
        };
        let click = |pos, button| {
            let press = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            [vec![egui::Event::PointerMoved(pos)], vec![press(true)], vec![press(false)]]
        };
        let at = frame(vec![]).2;
        for events in click(at, egui::PointerButton::Secondary) {
            assert!(!frame(events).0);
        }
        frame(vec![]);
        let seen = frame(vec![]).1;
        let paste = seen.iter().find(|(name, _)| name == "Pegar").unwrap_or_else(|| panic!("sin menú: {seen:?}")).1;
        let mut asked = false;
        for events in click(paste.center(), egui::PointerButton::Primary) {
            asked |= frame(events).0;
        }
        assert!(asked, "no pide lo copiado");
        // La ventana contesta en el cuadro siguiente, y tiene que llegar a este campo.
        frame(vec![egui::Event::Paste(" y Beto".into())]);
        assert_eq!(frame(vec![]).3, "Ana y Beto");
    }

    #[test]
    fn links_in_the_chat_open_with_a_click() {
        let ctx = egui::Context::default();
        style(&ctx);
        ctx.enable_accesskit();
        // El ancho del chat cuando hay algo en el centro.
        let width = 216.0;
        let mut time = 0.0;
        let mut frame = |text: &str, events: Vec<egui::Event>| {
            time += 0.05;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 400.0)));
            let input = egui::RawInput { screen_rect, time: Some(time), events, ..Default::default() };
            let (mut drawn, mut plain) = (egui::Rect::NOTHING, egui::Rect::NOTHING);
            let output = ctx.run_ui(input, |ui| {
                drawn = ui.scope(|ui| message(ui, text)).response.rect;
                plain = ui.add(Label::new(text).wrap()).rect;
            });
            let opened = output.platform_output.commands.into_iter().filter_map(|command| match command {
                egui::OutputCommand::OpenUrl(link) => Some(link.url),
                _ => None,
            });
            let update = output.platform_output.accesskit_update;
            let heard = update.iter().flat_map(|update| &update.nodes);
            let heard = heard.filter(|(_, n)| n.role() == egui::accesskit::Role::Link).filter_map(|(_, n)| n.label());
            let heard = heard.map(str::to_owned).collect::<Vec<_>>();
            (opened.collect::<Vec<_>>(), labels(update), drawn, plain, heard)
        };
        let link = format!("https://www.youtube.com/watch?v={}", "MenPBh5YogM".repeat(8));
        for text in ["hola", "hola\n\nchau", &"una palabra ".repeat(20), &link, &format!("mirá esto: {link} está muy bueno")] {
            frame(text, vec![]);
            let (_, _, drawn, plain, _) = frame(text, vec![]);
            assert!(drawn.width() < width + 1.0, "se sale: {text}");
            assert!((drawn.height() - plain.height()).abs() < 1.0, "no ocupa lo mismo: {text}");
        }

        let text = format!("mirá esto: {link}");
        frame(&text, vec![]);
        assert_eq!(frame(&text, vec![]).4, [link.clone()], "un lector de pantalla no lo ve como link");
        let place = frame(&text, vec![]).1.into_iter().find(|(name, _)| *name == link).expect("no hay link").1;
        let mut opened = Vec::new();
        let press = |pressed| egui::Event::PointerButton {
            pos: place.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for events in [vec![egui::Event::PointerMoved(place.center())], vec![press(true)], vec![press(false)], vec![]] {
            opened.extend(frame(&text, events).0);
        }
        assert_eq!(opened, [link]);
    }

    /// Dibuja la sala sin ventana, y toca los botones por su nombre.
    struct Bench {
        ctx: egui::Context,
        size: Vec2,
        time: f64,
        session: Session,
        config: Config,
        devices: Devices,
        updates: Updates,
        faces: Faces,
        pictures: Pictures,
    }

    impl Bench {
        fn new(room: Arc<Room>, config: Config) -> Self {
            let ctx = egui::Context::default();
            style(&ctx);
            ctx.enable_accesskit();
            let runtime = tokio::runtime::Handle::current();
            let updates = Updates { runtime, notify: Arc::new(|| {}), offer: None, getting: None, failed: None };
            let devices = Devices { mics: vec![], speakers: vec![] };
            let session = Session::new(room, &config, None);
            let (pictures, faces) = (Pictures::new(), Faces::new(Arc::new(|| {}), Photo::default()));
            Self { ctx, size: vec2(1200.0, 900.0), time: 0.0, session, config, devices, updates, faces, pictures }
        }

        /// Lo que hay a la vista, con su lugar.
        fn frame(&mut self, events: Vec<egui::Event>) -> (Option<Exit>, Vec<(String, egui::Rect)>) {
            self.time += 0.05;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.size));
            let input = egui::RawInput { screen_rect, time: Some(self.time), events, ..Default::default() };
            let mut exit = None;
            let output = self.ctx.run_ui(input, |ui| {
                let Self { session, pictures, config, devices, updates, faces, .. } = self;
                let now = session.show(ui, pictures, config, devices, updates, faces);
                exit = now.or(exit.take());
            });
            (exit, labels(output.platform_output.accesskit_update))
        }

        fn find(&mut self, name: &str) -> egui::Rect {
            for _ in 0..2 {
                self.frame(vec![]);
            }
            let seen = self.frame(vec![]).1;
            seen.iter().find(|(label, _)| label == name).unwrap_or_else(|| panic!("no está {name}: {seen:?}")).1
        }

        fn click_at(&mut self, pos: egui::Pos2) -> Option<Exit> {
            let button = egui::PointerButton::Primary;
            let press = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![press(true)]);
            self.frame(vec![press(false)]).0
        }

        fn click(&mut self, name: &str) -> Option<Exit> {
            let place = self.find(name);
            self.click_at(place.center())
        }
    }

    /// Abre el micrófono unos segundos, como la siguiente.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_room_fits_and_never_closes_by_accident() {
        let (ana, net) = room("Ana").await;
        ana.set_muted(true);
        let beto = Room::join(ana.code.clone(), "Beto", net, Arc::new(|| {})).await.unwrap();
        while ana.members().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut bench = Bench::new(ana, Config::default());
        let settings = "Ajustes de sonido y teclas";
        let bar =
            ["Activar micrófono", "Dejar de oír a los demás", "Compartir pantalla", settings, "Cerrar para todos", "Salir", "Activar la cámara"];
        for size in [vec2(720.0, 480.0), vec2(960.0, 640.0), vec2(2560.0, 1400.0)] {
            bench.size = size;
            let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let places = bar.map(|name| bench.find(name));
            for (i, place) in places.iter().enumerate() {
                assert!(whole.contains_rect(*place), "{} se sale en {size}: {place}", bar[i]);
                assert!(places[..i].iter().all(|other| !other.intersects(*place)), "{} se pisa en {size}", bar[i]);
            }
            let at = places[4].center();
            assert!(bench.click_at(at).is_none() && bench.session.confirm_close);
            bench.find("Cerrar sala");
            assert!(bench.click_at(at).is_none() && !bench.session.confirm_close, "el segundo clic tiene que cancelar");

            // Con algo en el centro, el chat queda a un botón de distancia, o al lado.
            bench.click(settings);
            bench.find("Listo");
            if size.x >= THREE_ZONES {
                bench.find("Mensaje");
                bench.click("Ocultar chat");
            }
            bench.click("Mostrar chat");
            bench.find("Mensaje");
            bench.click(settings);
        }
        bench.click("Beto, Escuchando");
        bench.click("Hablarle en privado a Beto");
        assert_eq!(bench.session.room.whispered().len(), 1);
        bench.click("Cerrar para todos");
        assert!(matches!(bench.click("Cerrar sala"), Some(Exit::CloseForEveryone)));
        bench.session.finish().leave().await;
        beto.leave().await;
    }

    /// Un grupo de Ana, con Beto adentro.
    async fn group_room() -> (Arc<Room>, Arc<Room>, Net) {
        let net = Net::Local(iroh::address_lookup::memory::MemoryLookup::new());
        let (member, silent) = (Membership::found("Los de siempre", Scope::Gaming), Arc::new(|| {}));
        let code = member.code.clone();
        let ana = Room::create(Kind::Group, "Los de siempre", member, "Ana", net.clone(), silent.clone()).await.unwrap();
        while ana.entry() != Entry::Open {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let beto = Room::join(code, "Beto", net.clone(), silent).await.unwrap();
        while [&ana, &beto].iter().any(|r| r.members().is_empty() || r.members()[0].card.is_none())
            || !beto.member().unwrap().has_admin()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (ana, beto, net)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn who_is_in_a_group_shows_without_entering() {
        let (ana, beto, net) = group_room().await;
        let mut outside = Membership::from(ana.code.clone());
        let fresh = || Glances::new(tokio::runtime::Handle::current(), Arc::new(|| {}), net.clone());
        assert_eq!(fresh().lines(&outside), ["Buscando quién está conectado…"]);
        for (create, expected) in
            [(false, &["Conectados: Ana, Beto"][..]), (true, &["General: Ana, Beto"][..])]
        {
            if create {
                ana.decide(|me| me.create_subgroup("PoE 2"));
            }
            let mut glances = fresh();
            glances.ask(outside.clone());
            let learned = loop {
                if let Some(member) = glances.settle().pop().filter(|member| glances.lines(member) == expected) {
                    break member;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            outside = learned;
            assert_eq!(glances.lines(&outside), expected);

            // Y es lo que aparece al pasar el mouse.
            let ctx = egui::Context::default();
            style(&ctx);
            ctx.enable_accesskit();
            let mut said = Vec::new();
            for frame in 0..30 {
                let events = if frame == 1 { vec![egui::Event::PointerMoved(egui::pos2(30.0, 20.0))] } else { vec![] };
                let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 300.0)));
                let input = egui::RawInput { screen_rect, time: Some(frame as f64 * 0.1), events, ..Default::default() };
                let output = ctx.run_ui(input, |ui| {
                    let button = ui.add_sized(vec2(200.0, 40.0), Button::new("Los de siempre"));
                    glances.hover(button, &outside);
                });
                let nodes = output.platform_output.accesskit_update.map(|update| update.nodes).unwrap_or_default();
                said = nodes.iter().filter_map(|(_, n)| Some(n.value()?.to_owned())).collect();
            }
            assert_eq!(said, expected, "al pasar el mouse");
        }
        assert_eq!(outside.subgroups().len(), 1);
        assert_eq!(outside.name(), Some("Los de siempre"));
        for room in [ana, beto] {
            room.leave().await;
        }
    }

    /// Lo que un admin hace, con los botones de verdad. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_a_group_is_managed_from_the_room() {
        let (ana, beto, _) = group_room().await;
        ana.set_muted(true);
        let mut bench = Bench::new(ana.clone(), Config::default());
        for size in [vec2(720.0, 480.0), vec2(1200.0, 900.0)] {
            bench.size = size;
            bench.click("Administrar el grupo");
            for name in ["Nombre del subgrupo nuevo", "Listo"] {
                let place = bench.find(name);
                assert!(place.width() > 60.0 && place.right() < size.x, "{name} en {size}: {place}");
            }
            bench.click("Listo");
        }
        bench.click("Administrar el grupo");
        bench.click("Nombre del subgrupo nuevo");
        bench.frame(vec![egui::Event::Text("PoE 2".into())]);
        bench.click("Crear");
        let [(id, name)] = &ana.member().unwrap().subgroups()[..] else { panic!("no se creó") };
        assert_eq!(name, "PoE 2");
        bench.click("Cualquiera del grupo");
        assert!(ana.member().unwrap().is_open());
        bench.click("Listo");
        bench.find("Sala General, estás aquí");
        assert!(matches!(bench.click("Pasar a PoE 2"), Some(Exit::Move(to)) if to == *id));

        bench.click("Beto, Escuchando");
        bench.click("Silenciar para todos: Beto");
        assert!(ana.member().unwrap().is_muted(&beto.member().unwrap().me()));
        bench.click("Devolverle la voz: Beto");
        bench.click("Nombrar admin: Beto");
        bench.find("Beto, admin, Escuchando");
        bench.click("Quitarle el admin: Beto");
        // Con un clic solo pregunta.
        bench.click("Sacar del grupo: Beto");
        assert!(ana.member().unwrap().expelled().is_empty());
        bench.click("Sí, sacar del grupo: Beto");
        assert_eq!(ana.member().unwrap().expelled().len(), 1);
        while beto.ended() != Some(End::Expelled) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        bench.size.y = 1100.0; // Está al final del panel.
        bench.click("Administrar el grupo");
        bench.click("Dejar volver: Beto");
        assert!(ana.member().unwrap().expelled().is_empty());
        bench.click("Borrar PoE 2");
        bench.click("Borrar");
        assert!(ana.member().unwrap().subgroups().is_empty());
        // Cambiar el código también pregunta antes.
        bench.click("Cambiar el código…");
        assert!(ana.moved().is_none());
        bench.click("Sí, cambiarlo");
        assert!(ana.moved().is_some_and(|new| new.code != ana.code && new.i_am_admin()));
        bench.session.finish().leave().await;
    }

    /// Quien mira la cámara pasa a ver la pantalla y la cámara sin tocar nada. Usa la GPU, y abre el
    /// micrófono unos segundos. La cámara es un archivo.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_camera_and_screen_at_once() {
        crate::camera::tests::fake(7, (640, 360), 900);
        let (ana, beto, _) = group_room().await;
        for room in [&ana, &beto] {
            room.set_deafened(true);
        }
        let (mine, theirs) = (Feed::from(ana.id()), Feed { from: ana.id(), extra: true });
        let mut bench = Bench::new(ana.clone(), Config::default());
        let mut other = Bench::new(beto.clone(), Config::default());
        bench.session.start_camera(Source::Camera(7));
        /// Dibuja las dos ventanas hasta que se cumpla.
        async fn until(what: &str, benches: [&mut Bench; 2], check: impl Fn(&Session, &Session) -> bool) {
            let [a, b] = benches;
            for _ in 0..400 {
                a.frame(vec![]);
                b.frame(vec![]);
                assert!(a.session.problem.is_none(), "{what}: {}", a.session.problem.as_ref().unwrap().text);
                if check(&a.session, &b.session) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("no pasó: {what}");
        }
        let size = |session: &Session, feed: Feed| {
            let watched = session.watching.iter().find(|w| w.feed == feed)?;
            watched.screen.picture.lock().unwrap().map(|(_, size)| size)
        };
        until("la cámara se anuncia", [&mut bench, &mut other], |_, b| b.room.members()[0].sharing.is_some()).await;
        assert!(beto.members()[0].camera);
        until("se ve la cámara sola", [&mut bench, &mut other], |_, b| size(b, mine) == Some((640, 360))).await;

        bench.session.start_screen(crate::capture::targets()[0].source, Some(720), Sound::Off);
        until("se ven las dos", [&mut bench, &mut other], |_, b| {
            assert!(b.watching.iter().any(|w| w.feed == mine), "dejó de ver");
            size(b, mine).is_some_and(|size| size.1 == 720) && size(b, theirs) == Some((640, 360))
        })
        .await;
        assert!(!beto.members()[0].camera && beto.members()[0].extra == Some((640, 360)));
        tokio::time::sleep(Duration::from_secs(2)).await;
        let fps = |feed| other.session.watching.iter().find(|w| w.feed == feed).unwrap().screen.meter.fps.load(Relaxed);
        eprintln!("pantalla {} FPS, cámara {} FPS", fps(mine), fps(theirs));

        // Si cierra la cámara no vuelve a abrirse sola, y se puede volver a pedir.
        other.find("Cámara de Ana");
        other.click("Dejar de ver la cámara de Ana");
        for _ in 0..5 {
            other.frame(vec![]);
        }
        assert_eq!(other.session.watching.len(), 1);
        other.click("Ver la pantalla de Ana");
        assert_eq!(other.session.watching.len(), 2);

        // Deja la pantalla, y la cámara sigue.
        bench.click("Dejar de compartir");
        until("queda la cámara", [&mut bench, &mut other], |_, b| {
            b.watching.len() == 1 && size(b, theirs) == Some((640, 360)) && b.room.members()[0].sharing.is_none()
        })
        .await;
        bench.click("Apagar la cámara");
        until("no queda nada", [&mut bench, &mut other], |_, b| b.watching.is_empty()).await;

        // Quien está escribiendo en una ventana angosta sigue en el chat aunque se encienda una cámara.
        bench.size = vec2(720.0, 480.0);
        bench.click("Mensaje");
        // Quien no es admin usa una sola.
        other.session.start_camera(Source::Camera(7));
        until("la cámara de Beto", [&mut bench, &mut other], |a, _| a.room.members()[0].sharing.is_some()).await;
        until("se abre sola", [&mut bench, &mut other], |a, _| size(a, beto.id().into()).is_some()).await;
        bench.find("Mensaje");
        assert!(bench.session.reading);
        bench.click("Volver al video");
        bench.find("Cámara de Beto");
        bench.find("Tú, sin cámara");
        other.find("Tu cámara");
        other.click("Compartir pantalla");
        assert!(other.session.choosing.is_none(), "las dos a la vez, sin ser admin");
        tokio::task::spawn_blocking(move || {
            drop((bench, other));
        })
        .await
        .unwrap();
        ana.leave().await;
        beto.leave().await;
        let _ = std::fs::remove_file(crate::camera::tests::FILES.lock().unwrap().remove(&7).unwrap());
    }

    /// El inicio con cuatro grupos guardados. En el primero hay gente.
    async fn app() -> (App, Arc<Room>, Arc<Room>) {
        let (ana, beto, net) = group_room().await;
        ana.decide(|me| (me.create_subgroup("Dota"), me.create_subgroup("PoE 2")));
        let mut app = App::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
        app.glances = Glances::new(tokio::runtime::Handle::current(), Arc::new(|| {}), net);
        app.config = Config { name: "Caro".into(), ..Config::default() };
        app.notice = None;
        app.config.groups = vec![crate::config::Group { name: "Los de siempre".into(), code: ana.code.clone() }];
        app.groups.keep(ana.code.clone().into());
        for (name, scope) in [("Álgebra I", Scope::Education), ("Familia", Scope::Calls), ("Torneo", Scope::Gaming)] {
            let member = Membership::found(name, scope);
            app.config.groups.push(crate::config::Group { name: name.into(), code: member.code.clone() });
            app.groups.keep(member);
        }
        (app, ana, beto)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_group_shows_who_is_there_before_entering() {
        let (mut app, ana, beto) = app().await;
        let ctx = egui::Context::default();
        style(&ctx);
        ctx.enable_accesskit();
        let mut time = 0.0;
        let mut frame = |app: &mut App, events: Vec<egui::Event>| {
            time += 0.5; // Dos clics seguidos no son uno doble.
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 1000.0)));
            let input = egui::RawInput { screen_rect, time: Some(time), events, ..Default::default() };
            // Lo que dice cada cosa: los botones en su nombre, y los textos en su valor.
            let nodes = ctx.run_ui(input, |ui| app.show(ui)).platform_output.accesskit_update.unwrap().nodes;
            let seen = nodes.iter().filter_map(|(_, node)| {
                let place = node.bounds().map_or(egui::Rect::NOTHING, |b| {
                    egui::Rect::from_min_max(egui::pos2(b.x0 as f32, b.y0 as f32), egui::pos2(b.x1 as f32, b.y1 as f32))
                });
                Some((node.label().or(node.value())?.to_owned(), place))
            });
            seen.collect::<Vec<_>>()
        };
        let mut click = |app: &mut App, name: &str| {
            let seen = (0..3).map(|_| frame(app, vec![])).last().unwrap();
            let pos = seen.iter().find(|(label, _)| label == name).unwrap_or_else(|| panic!("no está {name}: {seen:?}")).1.center();
            let button = egui::PointerButton::Primary;
            let press = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            for event in [egui::Event::PointerMoved(pos), press(true), press(false)] {
                frame(app, vec![event]);
            }
            frame(app, vec![]).into_iter().map(|(label, _)| label).collect::<Vec<_>>()
        };
        let has = |seen: &[String], text: &str| seen.iter().any(|label| label == text);
        // Los subgrupos no aparecen hasta elegir el grupo.
        let start = click(&mut app, "Crear o entrar con código");
        assert!(has(&start, "Entrar a una sala") && !has(&start, "Subgrupos"), "{start:?}");
        let deadline = Instant::now() + Duration::from_secs(20);
        let seen = loop {
            let seen = click(&mut app, "Grupo Los de siempre");
            if has(&seen, "Beto") && has(&seen, "Entrar a Dota") {
                break seen;
            }
            assert!(Instant::now() < deadline, "{seen:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert!(has(&seen, "Conectados: 2") && has(&seen, "Ana") && has(&seen, "Entrar"), "{seen:?}");
        assert!(matches!(app.screen, Screen::Home), "entró sin que lo pidan");
        let seen = click(&mut app, "Grupo Álgebra I");
        assert!(has(&seen, "Educación, hasta 50 personas") && !has(&seen, "Subgrupos"), "{seen:?}");
        // Para qué es se elige solo en los permanentes.
        let seen = click(&mut app, "Crear o entrar con código");
        assert!(!has(&seen, "Educación, hasta 50 personas"));
        click(&mut app, "Grupo permanente");
        click(&mut app, "Educación, hasta 50 personas");
        assert_eq!(app.scope, Scope::Education);
        click(&mut app, "Grupo Familia");
        click(&mut app, "Quitar de la lista");
        assert_eq!(app.config.groups.len(), 3);
        for room in [ana, beto] {
            room.leave().await;
        }
    }

    /// Dibuja sin ventana y deja la captura en `target/pruebas/vista`.
    struct Canvas {
        gpu: crate::gpu::Gpu,
        renderer: egui_directx11::Renderer,
        ctx: egui::Context,
        time: f64,
    }

    impl Canvas {
        fn new() -> Self {
            let gpu = crate::gpu::Gpu::for_window().unwrap();
            let ctx = egui::Context::default();
            style(&ctx);
            Self { renderer: egui_directx11::Renderer::new(&gpu.device).unwrap(), gpu, ctx, time: 0.0 }
        }

        /// Devuelve lo que tardó la CPU.
        fn draw(&mut self, size: Vec2, save: Option<&str>, show: impl FnMut(&mut Ui)) -> Duration {
            use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};
            self.time += 0.05;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size));
            let input = egui::RawInput { screen_rect, time: Some(self.time), ..Default::default() };
            let began = Instant::now();
            let output = self.ctx.run_ui(input, show);
            let size = (size.x as u32, size.y as u32);
            let (bind, misc) = (D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG(0));
            let target = self.gpu.texture(size, DXGI_FORMAT_R8G8B8A8_UNORM, bind, misc).unwrap();
            let mut view = None;
            unsafe { self.gpu.device.CreateRenderTargetView(&target, None, Some(&mut view)).unwrap() };
            let (shapes, ..) = egui_directx11::split_output(output);
            self.renderer.render(&self.gpu.context, &view.unwrap(), &self.ctx, shapes).unwrap();
            let took = began.elapsed();
            if let Some(name) = save {
                let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/pruebas/vista");
                std::fs::create_dir_all(&folder).unwrap();
                let pixels = crate::gpu::tests::pixels(&self.gpu, &target);
                let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
                std::fs::write(folder.join(format!("{name} {}x{}.rgba", size.0, size.1)), bytes).unwrap();
            }
            took
        }
    }

    /// Un profesor y sus alumnos, en un grupo de Educación.
    async fn lesson(students: &[&str]) -> (Arc<Room>, Vec<Arc<Room>>) {
        let net = Net::Local(iroh::address_lookup::memory::MemoryLookup::new());
        let member = Membership::found("Álgebra I", Scope::Education);
        let code = member.code.clone();
        let quiet: Notify = Arc::new(|| {});
        let teacher = Room::create(Kind::Group, "Álgebra I", member, "Profe", net.clone(), quiet.clone()).await.unwrap();
        while teacher.entry() != Entry::Open {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut rooms = Vec::new();
        for name in students {
            rooms.push(Room::join(code.clone(), name, net.clone(), quiet.clone()).await.unwrap());
        }
        let all = |room: &Arc<Room>| {
            let members = room.members();
            members.len() == students.len() && members.iter().all(|m| m.card.is_some())
        };
        while !all(&teacher) || !rooms.iter().all(|r| all(r) && r.member().unwrap().has_admin()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (teacher, rooms)
    }

    /// Lo que ve de la pizarra: cuántos trazos y de qué color es el último.
    fn written(room: &Room) -> Option<(usize, Option<u8>)> {
        let mut found = None;
        room.with_boards(|_, board| found = Some((board.strokes().len(), board.strokes().last().map(|s| s.ink))));
        found
    }

    async fn soon(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "no pasó: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// La pizarra y la mano, tocando los botones. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_a_class_with_a_board_and_hands() {
        let (teacher, students) = lesson(&["Ana", "Beto"]).await;
        let ana = students[0].clone();
        let mut pupil = Bench::new(ana.clone(), Config::default());
        let mut bench = Bench::new(teacher.clone(), Config::default());
        bench.session.room.set_deafened(true);
        pupil.session.room.set_deafened(true);

        pupil.click("Levantar la mano");
        soon("levanta la mano", || teacher.members()[0].hand.is_some()).await;
        bench.click("Ana, Pide hablar, 1.º");
        bench.find("Ana, sin cámara, con la mano levantada");
        bench.click("Bajar la mano: Ana");
        soon("el profesor la baja", || ana.hand().is_none()).await;
        pupil.find("Levantar la mano");

        bench.click("Abrir una pizarra");
        let drag = |bench: &mut Bench, from: Vec2, to: Vec2| {
            let sheet = bench.find("Tu pizarra");
            let at = |part: Vec2| sheet.min + part * sheet.size();
            let button = egui::PointerButton::Primary;
            let press = |pos, pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            bench.frame(vec![egui::Event::PointerMoved(at(from))]);
            bench.frame(vec![press(at(from), true)]);
            for i in 1..=10 {
                bench.frame(vec![egui::Event::PointerMoved(at(from + (to - from) * i as f32 / 10.0))]);
            }
            bench.frame(vec![press(at(to), false)]);
        };
        drag(&mut bench, vec2(0.1, 0.2), vec2(0.9, 0.2));
        bench.click("Azul");
        bench.click("Trazo medio");
        drag(&mut bench, vec2(0.1, 0.8), vec2(0.9, 0.8));
        soon("lo ven", || students.iter().all(|r| written(r) == Some((2, Some(4))))).await;
        pupil.find("Lo que dibuja Profe");
        let mut ends = Vec::new();
        ana.with_boards(|_, board| ends = board.strokes().iter().map(|s| (s.points[0], *s.points.last().unwrap(), s.wide)).collect());
        for (((x1, y1), (x2, y2), wide), (y, thick)) in ends.into_iter().zip([(0.2, 1), (0.8, 2)]) {
            let near = |a: u16, b: f32| (a as f32 / 65535.0 - b).abs() < 0.01;
            assert!(near(x1, 0.1) && near(x2, 0.9) && near(y1, y) && near(y2, y) && wide == thick);
        }
        bench.click("Goma");
        drag(&mut bench, vec2(0.5, 0.1), vec2(0.5, 0.3)); // Cruza solo el primero.
        soon("borra uno", || written(&ana) == Some((1, Some(4)))).await;
        bench.click("Rojo"); // Deja la goma.
        drag(&mut bench, vec2(0.2, 0.5), vec2(0.4, 0.5));
        soon("sigue dibujando", || written(&ana) == Some((2, Some(2)))).await;
        bench.click("Quitar el último trazo");
        soon("lo quita", || written(&ana) == Some((1, Some(4)))).await;

        // Nada de lo dibujado se pierde con un solo clic.
        bench.click("Borrar todo");
        assert_eq!(written(&teacher).unwrap().0, 1);
        bench.click("Sí, borrar todo");
        soon("vacía", || written(&ana) == Some((0, None))).await;
        drag(&mut bench, vec2(0.2, 0.5), vec2(0.4, 0.5));
        bench.click("Cerrar la pizarra");
        assert!(written(&teacher).is_some());

        // Todo entra en la ventana más chica, y nada queda tapado.
        for size in [vec2(720.0, 480.0), vec2(960.0, 640.0)] {
            bench.size = size;
            let names = ["Blanco", "Amarillo", "Rojo", "Verde", "Azul", "Trazo grueso", "Goma", "Quitar el último trazo", "Borrar todo", "Tu pizarra"];
            let places: Vec<_> = names.iter().map(|name| bench.find(name)).collect();
            let seen = bench.frame(vec![]).1;
            let closes = seen.iter().filter(|(label, _)| label == "Sí, cerrar la pizarra").map(|(_, place)| *place);
            let places: Vec<_> = places.into_iter().chain(closes).collect();
            assert_eq!(places.len(), names.len() + 1);
            for (i, place) in places.iter().enumerate() {
                assert!(egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(*place) && place.width() > 20.0, "{place} en {size}");
                assert!(places[..i].iter().all(|other| !other.shrink(0.5).intersects(*place)), "se tapan en {size}: {places:?}");
            }
        }
        bench.click("Sí, cerrar la pizarra");
        soon("se cierra", || written(&ana).is_none()).await;

        // Encima de lo que comparte: se abre desde su propia pantalla, y se cierra con ella.
        bench.size = vec2(1200.0, 900.0);
        bench.session.start_screen(targets()[0].source, Some(720), Sound::Off);
        bench.pictures.insert(teacher.id().into(), (TextureId::default(), (1280, 720)));
        bench.click("Dibujar sobre tu pantalla");
        bench.find("Negro");
        let place = bench.find("Tu transmisión").center();
        bench.click_at(place);
        soon("un punto", || written(&ana) == Some((1, Some(2)))).await;
        bench.click("Dejar de compartir");
        bench.frame(vec![]);
        soon("se va con la pantalla", || written(&ana).is_none()).await;
        tokio::task::spawn_blocking(move || drop((bench, pupil))).await.unwrap();
        for room in students.into_iter().chain([teacher]) {
            room.leave().await;
        }
    }

    /// Capturas de una clase con pizarra, y lo que cuesta dibujar una llena. Usa la GPU y el micrófono.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_a_board_in_class() {
        use crate::board::{MAX_POINTS, Piece};
        let (teacher, students) = lesson(&["Ana", "Beto", "Carla", "Dani", "Emilia Fernández", "Fede", "Gabi"]).await;
        students[4].raise_hand(true);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        students[1].raise_hand(true);
        teacher.set_board(Some(Surface::Blank));
        let mut id = 0;
        let mut line = |ink, wide, points: &mut dyn Iterator<Item = (f32, f32)>| {
            id += 1;
            let points = points.map(|(x, y)| ((x * 65535.0) as u16, (y * 65535.0) as u16)).collect();
            assert!(teacher.draw(Piece { id, ink, wide, points }));
        };
        line(0, 0, &mut [(0.1, 0.8), (0.9, 0.8)].into_iter());
        line(0, 0, &mut [(0.5, 0.92), (0.5, 0.08)].into_iter());
        line(1, 1, &mut (0..80).map(|i| i as f32 / 79.0).map(|t| (0.2 + t * 0.6, 0.8 - 0.62 * (1.0 - (2.0 * t - 1.0).powi(2)))));
        line(4, 1, &mut (0..90).map(|i| i as f32 / 89.0).map(|t| (0.12 + t * 0.76, 0.5 + 0.18 * (t * 12.0).sin())));
        line(2, 2, &mut (0..40).map(|i| i as f32 / 39.0 * 6.29).map(|a| (0.5 + 0.03 * a.cos(), 0.18 + 0.053 * a.sin())));
        soon("todos la ven", || students.iter().all(|r| written(r) == Some((5, Some(2))))).await;
        let mut canvas = Canvas::new();
        let mut views = Vec::new();
        for (name, room) in [("pizarra-profe", &teacher), ("pizarra-alumno", &students[1])] {
            room.set_deafened(true);
            let mut bench = Bench::new(room.clone(), Config::default());
            for size in [vec2(1280.0, 800.0), vec2(720.0, 480.0)] {
                for save in [None, None, Some(name)] {
                    let Bench { session, pictures, config, devices, updates, faces, .. } = &mut bench;
                    canvas.draw(size, save, |ui| drop(session.show(ui, pictures, config, devices, updates, faces)));
                }
            }
            views.push(bench);
        }
        for fill in [0, MAX_POINTS / 40 / 3, MAX_POINTS / 40 - 8] {
            for i in 0..fill as u32 {
                let (x, y) = ((i % 30) as f32 / 31.0, (i / 30) as f32 / 26.0);
                let points = (0..40).map(|k| (((x + k as f32 / 1400.0) * 65535.0) as u16, ((y + (k as f32).sin() / 90.0 + 0.02) * 65535.0) as u16));
                teacher.draw(Piece { id: 1000 + fill as u32 * 1000 + i, ink: 0, wide: 1, points: points.collect() });
            }
            let Bench { session, pictures, config, devices, updates, faces, .. } = &mut views[0];
            let took: Duration = (0..60)
                .map(|_| canvas.draw(vec2(1920.0, 1040.0), None, |ui| drop(session.show(ui, pictures, config, devices, updates, faces))))
                .sum();
            eprintln!("dibujar 1920x1040 con {:?} trazos: {:.2} ms de CPU", written(&teacher).unwrap().0, took.as_secs_f32() * 1000.0 / 60.0);
        }
        tokio::task::spawn_blocking(move || drop(views)).await.unwrap();
        for room in students.into_iter().chain([teacher]) {
            room.leave().await;
        }
    }

    /// Capturas del inicio y de una clase de 50. Usa la GPU, y abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_home_and_a_class_of_fifty() {
        let (mut app, ana, beto) = app().await;
        let mut canvas = Canvas::new();
        for (name, group, kind) in [("inicio", None, Kind::Group), ("inicio-grupo", Some(0), Kind::Room), ("inicio-clase", Some(1), Kind::Room)] {
            app.selected = group.map(|i: usize| app.config.groups[i].code.clone());
            app.kind = kind;
            for size in [vec2(1100.0, 760.0), vec2(720.0, 480.0)] {
                for _ in 0..if group == Some(0) { 100 } else { 4 } {
                    canvas.draw(size, None, |ui| app.show(ui));
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                canvas.draw(size, Some(name), |ui| app.show(ui));
            }
        }
        for room in [ana, beto] {
            room.leave().await;
        }

        let net = Net::Local(iroh::address_lookup::memory::MemoryLookup::new());
        let rooms = crate::net::tests::class(&net).await;
        rooms[7].set_muted(false);
        rooms[1].set_deafened(true);
        let mut bench = Bench::new(rooms[1].clone(), Config::default());
        while rooms[1].members().len() < 49 || rooms[1].members().iter().any(|m| m.card.is_none()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut show = |canvas: &mut Canvas, size, save| {
            let Bench { session, pictures, config, devices, updates, faces, .. } = &mut bench;
            canvas.draw(size, save, |ui| drop(session.show(ui, pictures, config, devices, updates, faces)))
        };
        for size in [vec2(1280.0, 800.0), vec2(720.0, 480.0), vec2(1920.0, 1040.0)] {
            (0..3).for_each(|_| _ = show(&mut canvas, size, None));
            show(&mut canvas, size, Some("clase"));
        }
        let took: Duration = (0..100).map(|_| show(&mut canvas, vec2(1920.0, 1040.0), None)).sum();
        eprintln!("dibujar 1920x1040 con 50 personas: {:.2} ms de CPU", took.as_secs_f32() * 10.0);
        for i in 0..500 {
            rooms[1].say(&format!("Mensaje {i}: {}", "un texto que ocupa más de un renglón ".repeat(3)));
        }
        let took: Duration = (0..100).map(|_| show(&mut canvas, vec2(1920.0, 1040.0), None)).sum();
        eprintln!("dibujar lo mismo con el chat lleno: {:.2} ms de CPU", took.as_secs_f32() * 10.0);
        let mut pane = |name: &str, settings, choosing| {
            (bench.session.settings, bench.session.choosing) = (settings, choosing);
            for save in [None, None, Some(name)] {
                let Bench { session, pictures, config, devices, updates, faces, .. } = &mut bench;
                canvas.draw(vec2(1280.0, 800.0), save, |ui| drop(session.show(ui, pictures, config, devices, updates, faces)));
            }
        };
        pane("ajustes", Some(Vec::new()), None);
        // Nombres inventados: los de verdad mostrarían lo que tiene abierto quien corre la prueba.
        let targets: Vec<_> = [(Source::Monitor(1), "Pantalla 1"), (Source::Window(2), "Un juego"), (Source::Window(3), "Presentación")]
            .map(|(source, name)| Target { source, name: name.into() })
            .into();
        let choice = Choice { source: Some(targets[0].source), targets, height: Some(1080), apps: Vec::new(), sound: Sound::Off };
        pane("compartir", None, Some(choice));
        tokio::task::spawn_blocking(move || drop(bench)).await.unwrap();
        for room in rooms {
            room.leave().await;
        }
    }

    /// Dibuja la sala de verdad, con seis cámaras, y deja capturas en `target/pruebas/vista`. Las
    /// cámaras son archivos. Usa la GPU, y abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn gpu_a_room_full_of_cameras() {
        use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};
        const NAMES: [&str; 8] = ["Beto", "Carla", "Dani", "Emilia Fernández", "Fede", "Gabi", "Hugo", "Inés"];
        let (ana, net) = room("Ana").await;
        ana.set_deafened(true);
        let mut others = Vec::new();
        for name in NAMES {
            others.push(Room::join(ana.code.clone(), name, net.clone(), Arc::new(|| {})).await.unwrap());
        }
        for i in 0..6 {
            crate::camera::tests::fake(20 + i, if i == 4 { (360, 640) } else { (1280, 720) }, 1500);
        }
        let start = |i: usize| Broadcast::start(others[i].clone(), Source::Camera(20 + i as u64), None, Sound::Off, false);
        let cameras: Vec<_> = (0..6).map(start).collect();
        others[1].speaking.store(true, Relaxed);
        let mut bench = Bench::new(ana.clone(), Config::default());

        let gpu = crate::gpu::Gpu::for_window().unwrap();
        let mut renderer = egui_directx11::Renderer::new(&gpu.device).unwrap();
        let mut open: HashMap<SharedId, TextureId> = HashMap::new();
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/pruebas/vista");
        std::fs::create_dir_all(&folder).unwrap();
        let mut draw = |bench: &mut Bench, save: Option<&str>| {
            bench.pictures.clear();
            for watching in &bench.session.watching {
                let Some((id, size)) = *watching.screen.picture.lock().unwrap() else { continue };
                let texture = *open.entry(id).or_insert_with(|| {
                    let texture = id.open(&gpu.device).unwrap();
                    let mut view = None;
                    unsafe { gpu.device.CreateShaderResourceView(&texture, None, Some(&mut view)).unwrap() };
                    renderer.register_user_texture(view.unwrap())
                });
                bench.pictures.insert(watching.feed, (texture, size));
            }
            bench.time += 0.05;
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, bench.size));
            let input = egui::RawInput { screen_rect, time: Some(bench.time), ..Default::default() };
            let ctx = bench.ctx.clone();
            let began = Instant::now();
            let output = ctx.run_ui(input, |ui| {
                let Bench { session, pictures, config, devices, updates, faces, .. } = &mut *bench;
                session.show(ui, pictures, config, devices, updates, faces);
            });
            let size = (bench.size.x as u32, bench.size.y as u32);
            let bind = D3D11_BIND_RENDER_TARGET;
            let target = gpu.texture(size, DXGI_FORMAT_R8G8B8A8_UNORM, bind, D3D11_RESOURCE_MISC_FLAG(0)).unwrap();
            let mut view = None;
            unsafe { gpu.device.CreateRenderTargetView(&target, None, Some(&mut view)).unwrap() };
            let (shapes, ..) = egui_directx11::split_output(output);
            renderer.render(&gpu.context, &view.unwrap(), &ctx, shapes).unwrap();
            let took = began.elapsed();
            if let Some(name) = save {
                let pixels = crate::gpu::tests::pixels(&gpu, &target);
                let bytes: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
                std::fs::write(folder.join(format!("{name} {}x{}.rgba", size.0, size.1)), bytes).unwrap();
            }
            took
        };
        for _ in 0..500 {
            draw(&mut bench, None);
            if bench.pictures.len() == 6 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(bench.pictures.len(), 6, "no llegaron todas las cámaras: {:?}", cameras.iter().map(Broadcast::failure).collect::<Vec<_>>());
        for (name, size) in [("camaras", vec2(1280.0, 800.0)), ("camaras", vec2(720.0, 480.0)), ("camaras", vec2(1920.0, 1040.0))] {
            bench.size = size;
            draw(&mut bench, None);
            draw(&mut bench, Some(name));
        }
        let took: Vec<_> = (0..200).map(|_| draw(&mut bench, None)).collect();
        eprintln!("dibujar 1920x1040 con 9 tarjetas: {:.2} ms de CPU", took.iter().sum::<Duration>().as_secs_f32() * 5.0);

        // Uno comparte pantalla: pasa al centro, y las cámaras a la tira.
        let shared = Broadcast::start(others[6].clone(), crate::capture::targets()[0].source, Some(720), Sound::Off, false);
        while ana.members().iter().all(|m| m.id != others[6].id() || m.sharing.is_none()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        bench.session.watch(others[6].id().into());
        for _ in 0..200 {
            draw(&mut bench, None);
            if bench.pictures.len() == 7 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        for (name, size) in [("pantalla", vec2(1280.0, 800.0)), ("pantalla", vec2(720.0, 480.0))] {
            bench.size = size;
            draw(&mut bench, None);
            draw(&mut bench, Some(name));
        }
        tokio::task::spawn_blocking(move || drop((bench, cameras, shared))).await.unwrap();
        for room in others.into_iter().chain([ana]) {
            room.leave().await;
        }
        for i in 0..6 {
            let _ = std::fs::remove_file(crate::camera::tests::FILES.lock().unwrap().remove(&(20 + i)).unwrap());
        }
    }

    /// Con el chat lleno se dibuja solo lo que se ve, y al subir aparece lo anterior. Abre el micrófono.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_a_full_chat_draws_only_what_shows() {
        let (ana, _net) = room("Ana").await;
        for i in 0..400 {
            ana.say(&format!("Mensaje {i} {}", "largo ".repeat(i % 40)));
        }
        let mut bench = Bench::new(ana.clone(), Config::default());
        let shown = |bench: &mut Bench, events: Vec<egui::Event>| {
            bench.frame(events);
            let seen = (0..3).map(|_| bench.frame(vec![]).1).last().unwrap();
            let number = |(label, _): &(String, egui::Rect)| label.strip_prefix("Mensaje ")?.split(' ').next()?.parse().ok();
            // Cada texto figura dos veces, y sin orden.
            seen.iter().filter_map(number).collect::<std::collections::BTreeSet<usize>>().into_iter().collect::<Vec<_>>()
        };
        let seen = shown(&mut bench, vec![]);
        assert!(seen.contains(&399) && seen.len() < 60, "{seen:?}");
        let pos = bench.find("Mensaje").center() - vec2(0.0, 100.0);
        let up = |y| {
            let (unit, phase) = (egui::MouseWheelUnit::Point, egui::TouchPhase::Move);
            vec![egui::Event::PointerMoved(pos), egui::Event::MouseWheel { unit, delta: vec2(0.0, y), modifiers: Default::default(), phase }]
        };
        // De a poco: los mensajes siguen uno tras otro, sin huecos ni saltos.
        let mut before = seen[0];
        for _ in 0..5 {
            let seen = shown(&mut bench, up(150.0));
            assert!(seen.windows(2).all(|pair| pair[1] == pair[0] + 1), "{seen:?}");
            assert!(seen[0] <= before && seen.contains(&before), "saltó de {before} a {seen:?}");
            before = seen[0];
        }
        let seen = shown(&mut bench, up(1e6));
        assert!(seen.contains(&0) && seen.len() < 60, "{seen:?}");
        tokio::task::spawn_blocking(move || drop(bench)).await.unwrap();
        ana.leave().await;
    }

    /// Lo que pasa en la sala no corta a quien está escribiendo. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_typing_goes_on_whatever_happens() {
        let (ana, net) = room("Ana").await;
        ana.set_muted(true);
        let mut bench = Bench::new(ana.clone(), Config::default());
        bench.click("Mensaje");
        let mut typed = String::new();
        let mut goes_on = |bench: &mut Bench, when: &str| {
            for letter in ["a", "b"] {
                bench.frame(vec![egui::Event::Text(letter.into())]);
                typed.push_str(letter);
            }
            assert_eq!(bench.session.drafts[&None], typed, "{when}");
        };
        goes_on(&mut bench, "sin nadie");
        let beto = Room::join(ana.code.clone(), "Beto", net, Arc::new(|| {})).await.unwrap();
        while ana.members().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        goes_on(&mut bench, "al entrar alguien");
        beto.set_sharing(Some((1920, 1080)));
        while ana.members().iter().all(|m| m.sharing.is_none()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        goes_on(&mut bench, "al compartir pantalla");
        while beto.members().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        beto.say_to(ana.id(), "hola");
        while ana.with_chat(|lines| lines.iter().all(|line| line.with.is_none())) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        goes_on(&mut bench, "al llegar un privado");
        bench.session.finish().leave().await;
        beto.leave().await;
    }

    /// Los controles están al mover el mouse y se van solos. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_full_screen_keeps_its_controls() {
        let (ana, net) = room("Ana").await;
        ana.set_muted(true);
        let beto = Room::join(ana.code.clone(), "Beto", net, Arc::new(|| {})).await.unwrap();
        beto.set_sharing(Some((1920, 1080)));
        while ana.members().iter().all(|m| m.sharing.is_none()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut bench = Bench::new(ana, Config::default());
        bench.pictures.insert(beto.id().into(), (TextureId::User(1), (1920, 1080)));
        bench.session.watch(beto.id().into());
        let controls = [
            "Activar micrófono",
            "Dejar de oír a los demás",
            "Silenciar la pantalla de Beto",
            "Volumen de Beto",
            "Salir de pantalla completa",
        ];
        for size in [vec2(1092.0, 614.0), vec2(2560.0, 1440.0)] {
            bench.size = size;
            bench.click("Pantalla completa");
            assert!(bench.session.full.is_some());
            bench.frame(vec![egui::Event::PointerMoved(egui::pos2(300.0, 200.0))]);
            let whole = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
            let places = controls.map(|name| bench.find(name));
            for (i, place) in places.iter().enumerate() {
                assert!(whole.contains_rect(*place) && place.top() > size.y / 2.0, "{} en {size}: {place}", controls[i]);
                assert!(places[..i].iter().all(|other| !other.intersects(*place)), "{} se pisa en {size}", controls[i]);
            }
            // Quieto un momento se van; al volver a moverlo, aparecen.
            tokio::time::sleep(Duration::from_millis(3100)).await;
            let seen = bench.frame(vec![]).1;
            assert!(seen.iter().all(|(name, _)| !controls.contains(&name.as_str())), "siguen: {seen:?}");
            bench.frame(vec![egui::Event::PointerMoved(egui::pos2(320.0, 200.0))]);
            bench.click("Activar micrófono");
            assert!(!bench.session.room.muted.load(Relaxed));
            bench.click("Silenciar micrófono");
            bench.click("Silenciar la pantalla de Beto");
            assert!(bench.session.watching[0].muted && bench.session.full.is_some());
            bench.click("Volver a oír la pantalla de Beto");
            bench.click("Salir de pantalla completa");
            assert!(bench.session.full.is_none());
        }
        bench.session.finish().leave().await;
        beto.leave().await;
    }

    /// Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_photos_are_drawn_at_their_exact_size() {
        let (ana, net) = room("Ana").await;
        ana.set_muted(true);
        let beto = Room::join(ana.code.clone(), "Beto", net, Arc::new(|| {})).await.unwrap();
        let photo: Photo = photo::tests::plain().into();
        beto.photo.send_replace(photo.clone());
        while ana.members().iter().all(|m| m.photo.is_empty()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut bench = Bench::new(ana, Config::default());
        bench.faces.mine = photo;
        bench.find("Cambiar o quitar tu foto");
        let sides = |bench: &Bench, who| {
            let drawn = &bench.faces.drawn;
            let of = |radius| drawn.get(&(who, radius)).map(|(_, side, texture)| (*side, texture.is_some()));
            (of(16), of(20))
        };
        assert_eq!(sides(&bench, Some(beto.id())), (Some((32, true)), None));
        assert_eq!(sides(&bench, None), (None, Some((40, true))));
        while beto.members().iter().all(|m| m.photo.is_empty()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // En otro monitor, con otra escala, se rehace.
        bench.ctx.set_pixels_per_point(1.5);
        bench.find("Cambiar o quitar tu foto");
        assert_eq!(sides(&bench, Some(beto.id())).0, Some((48, true)));
        // Lo que no es una foto deja la inicial.
        beto.photo.send_replace(Photo::from(*b"hola"));
        while bench.session.room.members()[0].photo.len() != 4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        bench.frame(vec![]);
        assert_eq!(sides(&bench, Some(beto.id())).0, Some((48, false)));
        bench.session.finish().leave().await;
        beto.leave().await;
    }

    /// Por internet, sin conexión directa y sin permiso en el firewall. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn public_an_indirect_link_offers_the_permission() {
        let (far, silent): (_, Notify) = (Net::OnlyRelay, Arc::new(|| {}));
        let ana = Room::create(Kind::Room, "Lejos", code::generate(), "Ana", far, silent).await.unwrap();
        ana.set_muted(true);
        while ana.entry() != Entry::Open {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let beto = Room::join(ana.code.clone(), "Beto", Net::OnlyRelay, Arc::new(|| {})).await.unwrap();
        while ana.members().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut bench = Bench::new(ana, Config::default());
        let offers = |bench: &mut Bench| bench.frame(vec![]).1.iter().any(|(name, _)| name == "Permitir");
        assert!(!offers(&mut bench), "todas empiezan indirectas");
        tokio::time::sleep(Duration::from_millis(10_100)).await;
        assert!(offers(&mut bench));
        bench.click("Cerrar aviso");
        assert!(!offers(&mut bench), "no insiste");
        bench.session.finish().leave().await;
        beto.leave().await;
    }

    /// `cargo test real_ -- --ignored --nocapture --test-threads 1`. Abre el micrófono unos segundos.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_keys_come_back_when_choosing_is_left_halfway() {
        let mut config = Config::default();
        config.keys.whisper = serde_json::from_str("[119]").unwrap(); // F8
        let mut bench = Bench::new(room("Ana").await.0, config);
        let settings = "Ajustes de sonido y teclas";
        for leave in ["Compartir pantalla", settings] {
            bench.click(settings);
            bench.click("Tecla para silenciar el micrófono");
            assert!(bench.session.recording.is_some() && bench.session.hotkeys.is_none(), "no se está eligiendo");
            bench.click(leave);
            assert!(bench.session.recording.is_none() && bench.session.hotkeys.is_some(), "sin teclas tras tocar {leave}");
        }
        bench.session.finish().leave().await;
    }
}
