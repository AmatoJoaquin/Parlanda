//! Sala P2P. Cada miembro se conecta directo con todos los demás (malla).
//!
//! Para entrar hace falta encontrar a alguien: uno de los miembros atiende la "puerta", un
//! segundo endpoint cuya identidad se deriva del código. Quien llega llama ahí, demuestra que
//! conoce el código y recibe la lista de miembros. Si quien atiende se va, otro toma el puesto.
//!
//! Cada subgrupo de un grupo es una sala como cualquier otra, con su propia puerta. Lo que se sabe
//! de las demás se pregunta en la puerta de cada una, sin entrar.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, PublicKey, SecretKey, Signature, Watcher,
    endpoint::{
        ConnectOptions, Connection, ConnectionError, Incoming, QuicTransportConfig, RecvStream, SendStream, TransportErrorCode,
        VarInt, presets,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

use crate::{
    audio::{Audience, Chimes, Cue, Jitter, Mic},
    board::{Board, Piece, Surface, pack},
    code::Keys,
    gpu::Size,
    group::{Book, MAIN, Membership, Scope, Signed},
    pace::Pace,
    photo::{self, Photo},
    stream::{Feed, Video},
    update::{self, Offer},
};

/// En una sala temporal, en un subgrupo y en un grupo común.
pub const MAX_MEMBERS: usize = 10;
/// En la sala más grande que puede haber: la de un grupo de Educación.
pub const MAX_PEOPLE: usize = 50;
pub const MAX_NAME: usize = 24;
pub const MAX_CHAT: usize = 2000;
const MAX_CHAT_LINES: usize = 500;
const MAX_FRAME: usize = 64 * 1024;

/// Al conectarse se elige la mayor que conozcan los dos: con la 3 no hay mensajes privados, y con
/// la 4 no hay admins, subgrupos ni segunda transmisión, con la 5 no se puede seguir a un grupo que
/// cambió de código, y con la 6 no hay pizarra ni manos levantadas. A quien usa una vieja no se le puede
/// mandar nada que no conozca porque corta la conexión.
const MESH: &[u8] = b"parlanda/malla/7";
// Los nombres que siguen y los de las puertas son de cuando la app se llamaba DSLite. No se ven, y si
// cambiaran nadie con una versión anterior podría conectarse.
const MOVING_MESH: &[u8] = b"dslite/malla/6";
const GROUP_MESH: &[u8] = b"dslite/malla/5";
const PRIVATE_MESH: &[u8] = b"dslite/malla/4";
const OLD_MESH: &[u8] = b"dslite/malla/3";
const MESHES: [&[u8]; 6] = [MESH, MOVING_MESH, GROUP_MESH, PRIVATE_MESH, OLD_MESH, update::ALPN];
const DOOR: &[u8] = b"dslite/puerta/3";
/// La que además dice para qué es el grupo. Uno que no es Gaming solo tiene esta: las versiones que no
/// la conocen no pasarían de 10 personas, y así se enteran de que tienen que actualizar.
const SCOPED_DOOR: &[u8] = b"dslite/puerta/4";
/// En la puerta de un grupo: preguntar quiénes están, sin entrar. Desde la 0.9.
const LOOK: &[u8] = b"dslite/presentes/1";

const LEFT: VarInt = VarInt::from_u32(1);
const ROOM_CLOSED: VarInt = VarInt::from_u32(2);
const REJECTED: VarInt = VarInt::from_u32(3);
const REPLACED: VarInt = VarInt::from_u32(4);

const HANDSHAKE: Duration = Duration::from_secs(12);
const KNOCK: Duration = Duration::from_secs(5);
/// Cuánto se espera a que vuelva alguien que se cortó sin despedirse.
const RECONNECT: Duration = Duration::from_secs(45);
/// Sin noticias durante este tiempo, el enlace se da por cortado.
const IDLE: Duration = Duration::from_secs(15);
/// Cada cuánto se pregunta quiénes están en las otras salas del grupo.
const LOOK_AROUND: Duration = Duration::from_secs(12);
/// Cuánto se junta lo que se dibuja antes de mandarlo.
const INK: Duration = Duration::from_millis(120);
/// Lo que se le da a quien sacaron para que se entere y se vaya solo.
const FAREWELL: Duration = Duration::from_secs(2);

pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Por dónde se encuentran los equipos.
#[derive(Clone)]
pub enum Net {
    /// Descubrimiento y relays públicos de iroh.
    Public,
    /// Sin salir del equipo, para las pruebas.
    #[cfg(test)]
    Local(iroh::address_lookup::memory::MemoryLookup),
    /// Por internet y sin conexión directa, como cuando el router no la permite.
    #[cfg(test)]
    OnlyRelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fail {
    NotFound,
    Full,
    Offline,
    /// La sala usa una versión más nueva, y de ahí mismo se puede descargar.
    Newer(Offer),
    /// La sala usa una versión más vieja.
    Older,
    /// Un admin lo sacó del grupo.
    Expelled,
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Fail::NotFound => "No hay nadie en una sala con ese código. Revísalo o pide que la abran.",
            Fail::Full => "La sala está llena: ya no entra nadie más.",
            Fail::Offline => "No se pudo conectar. Revisa tu conexión a internet y vuelve a intentar.",
            Fail::Newer(_) => "Esa sala usa una versión más nueva de Parlanda. Actualiza y vuelve a entrar.",
            Fail::Older => "Esa sala usa una versión anterior de Parlanda. Quien la abrió tiene que actualizar.",
            Fail::Expelled => "Un admin te sacó de ese grupo. Solo un admin puede dejarte volver.",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Temporal: el código muere con ella.
    Room,
    /// Permanente: cualquiera que tenga el código guardado puede volver a abrirlo.
    Group,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Info {
    pub name: String,
    pub kind: Kind,
    creator: EndpointId,
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    name: String,
    muted: bool,
    deafened: bool,
    door: bool,
    /// Tamaño de lo que está transmitiendo.
    sharing: Option<Size>,
    addr: EndpointAddr,
    /// A quién ve este miembro; así la malla se completa sola si a alguien le falta un enlace.
    members: Vec<EndpointAddr>,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    proof: [u8; 32],
    state: State,
}

#[derive(Serialize, Deserialize)]
struct Knock {
    proof: [u8; 32],
    /// `None` cuando solo se pregunta quién atiende, sin intención de entrar.
    joining: Option<EndpointAddr>,
}

#[derive(Serialize, Deserialize)]
enum Answer {
    Welcome { holder: EndpointId, info: Info, members: Vec<EndpointAddr> },
    Full,
}

#[derive(Serialize, Deserialize)]
enum Msg {
    State(State),
    Chat(String),
    /// Empezar o dejar de mirar lo que transmite quien recibe el mensaje.
    Watch(bool),
    /// Solo para quien lo recibe. Desde la malla 4.
    Private(String),
    // Lo que sigue, desde la malla 5.
    /// Quién es en el grupo, con la firma que lo demuestra.
    Card((PublicKey, Signature)),
    /// Lo que decidieron los admins.
    Book(Book),
    /// Quiénes están en las otras salas del grupo.
    Around(Vec<(u32, Seen)>),
    /// Si lo que transmite es su cámara, y el tamaño de su segunda transmisión.
    Streams { camera: bool, extra: Option<Size> },
    /// Como `Watch`, para la segunda transmisión.
    WatchExtra(bool),
    // Lo que sigue, desde la malla 6.
    /// Quien fundó el grupo le cambió el código, y este es el nuevo. Lo otro es para qué es.
    Moved(String, Option<Signed<Scope>>),
    // Lo que sigue, desde la malla 7.
    /// Hace cuántos segundos levantó la mano, o `None` si la bajó.
    Hand(Option<u32>),
    /// Un admin le baja la mano a quien recibe el mensaje.
    Lower,
    /// Abre una pizarra vacía, vacía la que había o la cierra.
    Board(Option<Surface>),
    Ink(Vec<Piece>),
    /// Los trazos que se borran.
    Erase(Vec<u32>),
}

/// Lo que se dibujó y todavía no se les mandó a los demás.
#[derive(Default)]
struct Desk {
    board: Option<Board>,
    fresh: Vec<Piece>,
    erased: Vec<u32>,
    /// Ya hay quien lo mande dentro de un momento.
    leaving: bool,
}

/// Quiénes están en una sala del grupo a la que no se entró.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub names: Vec<String>,
    /// Los que hay cuando contesta una versión que no dice los nombres.
    pub unnamed: u32,
}

impl Seen {
    pub fn count(&self) -> usize {
        self.names.len() + self.unnamed as usize
    }

    fn cleaned(mut self) -> Self {
        self.names.truncate(MAX_PEOPLE);
        self.names.iter_mut().for_each(|name| *name = clean(name, MAX_NAME));
        self.unnamed = self.unnamed.min(MAX_PEOPLE as u32);
        self
    }
}

#[derive(Serialize, Deserialize)]
struct Question {
    proof: [u8; 32],
    /// Se aprovecha para ponerse al día los dos: así se entera de los subgrupos quien está solo.
    book: Book,
    /// Si pregunta una sala del grupo: cuál es y quiénes están en ella.
    from: Option<(u32, Seen)>,
}

/// Lo que solo tienen los grupos permanentes.
pub struct Group {
    me: Mutex<Membership>,
    /// En qué sala del grupo se está.
    pub here: u32,
    /// Quiénes están en las otras, y cuándo se supo.
    around: Mutex<BTreeMap<u32, (Seen, Instant)>>,
    keys: Mutex<HashMap<u32, Keys>>,
    /// Un admin silenció a este usuario.
    muted: AtomicBool,
    /// Con quién seguir en el grupo que reemplaza a este.
    moved: Mutex<Option<Membership>>,
    /// Cambia cuando hay algo nuevo que guardar.
    pub revision: AtomicU32,
    /// Hay algo que contarles a las otras salas, o alguien vino de una o se fue a otra.
    stirred: tokio::sync::Notify,
}

/// Primer byte de cada datagrama: qué audio lleva.
const VOICE: u8 = 0;
const SOUND: u8 = 1;
/// Voz que no llega a toda la sala. Desde la malla 4; a los demás les va como voz común.
const WHISPER: u8 = 2;

pub struct Peer {
    pub id: EndpointId,
    conn: Connection,
    since: Instant,
    tx: mpsc::UnboundedSender<Msg>,
    state: Mutex<State>,
    /// El nombre que se muestra: el suyo, y algo más si hay otra persona con el mismo.
    shown: Mutex<String>,
    lost: AtomicBool,
    pub voice: Mutex<Jitter>,
    /// El sonido de lo que transmite.
    pub sound: Mutex<Jitter>,
    pub speaking: AtomicBool,
    /// Lo último que dijo no fue para toda la sala.
    whispers: AtomicBool,
    /// Cuándo se le escribió por última vez en cada chat.
    wrote: Mutex<BTreeMap<Option<EndpointId>, Instant>>,
    photo: Mutex<Photo>,
    /// Quién es en el grupo, si lo demostró.
    card: Mutex<Option<PublicKey>>,
    /// Un admin lo silenció.
    silenced: AtomicBool,
    streams: Mutex<(bool, Option<Size>)>,
    hand: Mutex<Option<Instant>>,
    board: Mutex<Option<Board>>,
}

/// Lo necesario para volver a una sala como la misma persona.
#[derive(Serialize, Deserialize)]
pub struct Saved {
    code: String,
    info: Info,
    key: [u8; 32],
    members: Vec<EndpointAddr>,
    muted: bool,
    deafened: bool,
    #[serde(default)]
    whisper: Vec<(EndpointId, String)>,
    #[serde(default)]
    member: Option<Membership>,
}

pub struct ChatLine {
    /// `None` en los avisos de la sala.
    pub author: Option<String>,
    pub mine: bool,
    /// Con quién es la conversación, si es privada.
    pub with: Option<EndpointId>,
    pub unread: bool,
    pub text: String,
    pub time: String,
    /// Lo que ocupó dibujado: ancho y alto. Lo usa la ventana para saltear lo que no se ve.
    pub drawn: Option<(f32, f32)>,
}

pub struct Member {
    pub id: EndpointId,
    pub sharing: Option<Size>,
    pub name: String,
    pub muted: bool,
    pub deafened: bool,
    pub speaking: bool,
    /// Me susurra.
    pub whispers: bool,
    /// Su versión conoce los mensajes privados.
    pub private: bool,
    pub link: Link,
    pub photo: Photo,
    /// Quién es en el grupo.
    pub card: Option<PublicKey>,
    /// Lo que transmite es su cámara.
    pub camera: bool,
    /// Tamaño de su segunda transmisión: la cámara de quien también comparte pantalla.
    pub extra: Option<Size>,
    /// Si el grupo cambia de código, su app lo sigue sola.
    pub follows: bool,
    /// Desde cuándo tiene la mano levantada.
    pub hand: Option<Instant>,
    /// Su versión muestra la pizarra y las manos.
    pub board: bool,
}

/// Si los demás ya pueden entrar con el código.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    Opening,
    Open,
    Offline,
}

/// Por qué terminó una sala sin que lo pidiera este usuario.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    Closed,
    Full,
    /// Un admin sacó a este usuario.
    Expelled,
    /// Un admin borró el subgrupo.
    Removed,
    /// El grupo cambió de código: sigue en `Room::moved`.
    Moved,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    Direct(Duration),
    Relay(Duration),
    Lost,
}

pub struct Room {
    /// El que se comparte. En un subgrupo es el del grupo.
    pub code: String,
    pub group: Option<Group>,
    pub info: Info,
    pub name: String,
    pub muted: AtomicBool,
    pub deafened: AtomicBool,
    pub speaking: AtomicBool,
    pub video: Video,
    /// La segunda transmisión: la cámara, si además se comparte la pantalla.
    pub extra: Video,
    /// La foto propia: a cada uno se le manda la última, y otra vez si cambia.
    pub photo: watch::Sender<Photo>,
    pub mic: Mic,
    pub chimes: Chimes,
    /// A quiénes se les susurra. Siguen acá aunque se vayan: si no, la voz pasaría a oírse en toda
    /// la sala sin que nadie lo pida.
    whisper: Mutex<BTreeMap<EndpointId, String>>,
    /// Cuánto se amplifica la voz de cada persona, por nombre. Quien no está suena normal.
    pub gains: Mutex<BTreeMap<String, f32>>,
    sharing: Mutex<Option<Size>>,
    /// Lo mismo que `Peer::streams`, de este equipo.
    streams: Mutex<(bool, Option<Size>)>,
    hand: Mutex<Option<Instant>>,
    desk: Mutex<Desk>,
    keys: Keys,
    net: Net,
    ep: Endpoint,
    peers: Mutex<BTreeMap<EndpointId, Arc<Peer>>>,
    dialing: Mutex<HashSet<EndpointId>>,
    /// Admitidos en la puerta que todavía no terminaron de conectarse.
    admitted: Mutex<Vec<(EndpointAddr, Instant)>>,
    door: tokio::sync::Mutex<Option<Endpoint>>,
    has_door: AtomicBool,
    taking_door: AtomicBool,
    chat: Mutex<Vec<ChatLine>>,
    ended: Mutex<Option<End>>,
    offline: AtomicBool,
    /// Quiénes tienen una versión más nueva que esta.
    newer: Mutex<BTreeMap<EndpointId, update::Version>>,
    /// Este equipo ya se está yendo: ningún enlace caído es un corte.
    over: AtomicBool,
    notify: Notify,
    /// Para lo que se decide desde la ventana, que no está en un hilo de la red.
    runtime: tokio::runtime::Handle,
    /// Simula que no hay internet al abrir la puerta.
    #[cfg(test)]
    no_relay: AtomicBool,
}

impl Room {
    /// Abre una sala nueva. Vuelve enseguida: `entry` dice cuándo sirve el código.
    pub async fn create(
        kind: Kind,
        room_name: &str,
        member: impl Into<Membership>,
        name: &str,
        net: Net,
        notify: Notify,
    ) -> Result<Arc<Self>, Fail> {
        let room = Self::host(kind, room_name, member.into(), name, net, notify).await?;
        // El código es nuevo: no puede haber nadie más atendiendo.
        room.settle_door(true);
        Ok(room)
    }

    /// Abre un grupo guardado, en la sala que dice `member.here`. Si ya hay alguien dentro, se une
    /// de fondo.
    pub async fn open_group(
        member: impl Into<Membership>,
        group: &str,
        name: &str,
        net: Net,
        notify: Notify,
    ) -> Result<Arc<Self>, Fail> {
        let mut member = member.into();
        if member.is_expelled(&member.me()) {
            // Quizá ya lo dejaron volver y todavía no se enteró.
            look_group(net.clone(), &mut member, |_, _| {}).await;
            if member.is_expelled(&member.me()) {
                return Err(Fail::Expelled);
            }
        }
        let room = Self::host(Kind::Group, group, member, name, net, notify).await?;
        room.hush();
        room.settle_door(false);
        Ok(room)
    }

    async fn host(
        kind: Kind,
        room_name: &str,
        member: Membership,
        name: &str,
        net: Net,
        notify: Notify,
    ) -> Result<Arc<Self>, Fail> {
        let keys = derive(&member.room_code(member.here)).await;
        let ep = bind(&net, SecretKey::generate(), &MESHES).await.map_err(offline)?;
        let info = Info { name: clean(room_name, MAX_NAME), kind, creator: ep.id() };
        Ok(Self::start(member, info, keys, ep, name, net, notify))
    }

    pub async fn join(
        member: impl Into<Membership>,
        name: &str,
        net: Net,
        notify: Notify,
    ) -> Result<Arc<Self>, Fail> {
        let mut member = member.into();
        member.here = MAIN;
        let keys = derive(&member.code).await;
        let ep = bind(&net, SecretKey::generate(), &MESHES).await.map_err(offline)?;
        let mut answer = knock(&ep, &keys, true).await;
        if answer.is_err() {
            // La puerta pudo cambiar de manos justo ahora; un segundo intento lo cubre.
            answer = knock(&ep, &keys, true).await;
        }
        let (info, members, scope) = match answer {
            Ok((Answer::Welcome { info, members, .. }, scope)) => (info, members, scope),
            Ok((Answer::Full, _)) => {
                ep.close().await;
                return Err(Fail::Full);
            }
            Err(e) => {
                log(format_args!("la puerta no responde: {e:#}"));
                if speaks_another_version(&e) {
                    let door = keys.door.public();
                    let newer = compare(&ep, &keys).await.ok().flatten();
                    ep.close().await;
                    return Err(newer.map_or(Fail::Older, |version| Fail::Newer(Offer { version, from: door })));
                }
                // Sin relay a esta altura, el problema es la conexión y no el código.
                let online = reachable(&net, &ep).await.is_ok();
                ep.close().await;
                return Err(if online { Fail::NotFound } else { Fail::Offline });
            }
        };
        member.learn_scope(scope);
        let info = Info { name: clean(&info.name, MAX_NAME), ..info };
        let room = Self::start(member, info, keys, ep, name, net, notify);
        room.hush();

        // Se entra con el primero que conteste; el resto sigue conectándose de fondo.
        let (tx, mut rx) = mpsc::channel(MAX_PEOPLE);
        for addr in members.into_iter().take(MAX_PEOPLE) {
            let (room, tx) = (room.clone(), tx.clone());
            tokio::spawn(async move {
                if room.dial(addr).await {
                    let _ = tx.send(()).await;
                }
            });
        }
        drop(tx);
        if rx.recv().await.is_none() {
            room.leave().await;
            return Err(Fail::NotFound);
        }
        Ok(room)
    }

    pub fn saved(&self) -> Saved {
        Saved {
            code: self.code.clone(),
            info: self.info.clone(),
            key: self.ep.secret_key().to_bytes(),
            members: self.peers().iter().map(|p| p.addr()).collect(),
            muted: self.muted.load(Relaxed),
            deafened: self.deafened.load(Relaxed),
            whisper: self.whispered().into_iter().collect(),
            member: self.member(),
        }
    }

    /// Vuelve después de una caída con la misma identidad: para los demás es una reconexión.
    pub async fn resume(saved: Saved, name: &str, net: Net, notify: Notify) -> Result<Arc<Self>, Fail> {
        let member = saved.member.unwrap_or_else(|| saved.code.into());
        let keys = derive(&member.room_code(member.here)).await;
        let ep = bind(&net, SecretKey::from_bytes(&saved.key), &MESHES).await.map_err(offline)?;
        let room = Self::start(member, saved.info, keys, ep, name, net, notify);
        room.muted.store(saved.muted, Relaxed);
        room.deafened.store(saved.deafened, Relaxed);
        *room.whisper.lock().unwrap() = saved.whisper.into_iter().collect();
        for addr in saved.members {
            let room = room.clone();
            tokio::spawn(async move { room.dial(addr).await });
        }
        room.settle_door(false);
        Ok(room)
    }

    fn start(
        member: Membership,
        info: Info,
        keys: Keys,
        ep: Endpoint,
        name: &str,
        net: Net,
        notify: Notify,
    ) -> Arc<Self> {
        let room = Arc::new(Self {
            code: member.code.clone(),
            group: (info.kind == Kind::Group).then(|| Group {
                here: member.here,
                around: Default::default(),
                keys: Default::default(),
                muted: member.is_muted(&member.me()).into(),
                moved: Default::default(),
                revision: 0.into(),
                stirred: Default::default(),
                me: Mutex::new(member),
            }),
            info,
            name: clean(name, MAX_NAME),
            muted: false.into(),
            deafened: false.into(),
            speaking: false.into(),
            video: Default::default(),
            extra: Video::second(),
            photo: watch::channel(Photo::default()).0,
            mic: Default::default(),
            chimes: Default::default(),
            whisper: Default::default(),
            gains: Default::default(),
            sharing: Default::default(),
            streams: Default::default(),
            hand: Default::default(),
            desk: Default::default(),
            keys,
            net,
            ep,
            peers: Default::default(),
            dialing: Default::default(),
            admitted: Default::default(),
            door: Default::default(),
            has_door: false.into(),
            taking_door: false.into(),
            chat: Default::default(),
            ended: Default::default(),
            offline: false.into(),
            newer: Default::default(),
            over: false.into(),
            notify,
            runtime: tokio::runtime::Handle::current(),
            #[cfg(test)]
            no_relay: false.into(),
        });
        tokio::spawn({
            let room = room.clone();
            async move {
                while let Some(incoming) = room.ep.accept().await {
                    let room = room.clone();
                    tokio::spawn(async move {
                        match timeout(HANDSHAKE, room.greet(incoming)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => log(format_args!("conexión entrante rechazada: {e:#}")),
                            Err(_) => log(format_args!("conexión entrante sin respuesta")),
                        }
                    });
                }
            }
        });
        tokio::spawn({
            let room = room.clone();
            async move {
                let _ = reachable(&room.net, &room.ep).await;
                // La dirección se completa de a poco; los demás la usan para llamar.
                let mut addr = room.ep.watch_addr();
                loop {
                    room.broadcast_state();
                    tokio::select! {
                        changed = addr.updated() => if changed.is_err() { return },
                        _ = room.ep.closed() => return,
                    }
                }
            }
        });
        tokio::spawn(room.clone().keep_together());
        tokio::spawn(room.clone().keep_looking());
        room
    }

    // --- Lo que usa la interfaz ---

    pub fn id(&self) -> EndpointId {
        self.ep.id()
    }

    pub fn is_creator(&self) -> bool {
        self.info.kind == Kind::Room && self.info.creator == self.ep.id()
    }

    pub fn ended(&self) -> Option<End> {
        *self.ended.lock().unwrap()
    }

    pub fn entry(&self) -> Entry {
        if self.has_door.load(Relaxed) || !self.live().is_empty() {
            Entry::Open
        } else if self.offline.load(Relaxed) {
            Entry::Offline
        } else {
            Entry::Opening
        }
    }

    pub fn members(&self) -> Vec<Member> {
        let mut members: Vec<_> = self
            .peers()
            .iter()
            .map(|p| {
                let state = p.state.lock().unwrap();
                let (camera, extra) = *p.streams.lock().unwrap();
                let follows = self.follows(p);
                Member {
                    id: p.id,
                    sharing: state.sharing.filter(|_| !p.lost.load(Relaxed)),
                    name: p.name(),
                    muted: state.muted,
                    deafened: state.deafened,
                    speaking: p.speaking.load(Relaxed),
                    whispers: p.whispers.load(Relaxed),
                    private: p.knows_private(),
                    link: p.link(),
                    photo: p.photo.lock().unwrap().clone(),
                    card: *p.card.lock().unwrap(),
                    camera,
                    extra: extra.filter(|_| !p.lost.load(Relaxed)),
                    follows,
                    hand: *p.hand.lock().unwrap(),
                    board: p.knows_class(),
                }
            })
            .collect();
        // Primero quien pidió la palabra, en el orden en que la pidió.
        members.sort_by_key(|m| (m.hand.is_none(), m.hand, m.name.to_lowercase()));
        members
    }

    pub fn with_chat<R>(&self, read: impl FnOnce(&mut Vec<ChatLine>) -> R) -> R {
        read(&mut self.chat.lock().unwrap())
    }

    pub fn say(&self, text: &str) {
        let text = clean(text, MAX_CHAT);
        if text.is_empty() {
            return;
        }
        let mut missed = Vec::new();
        for peer in self.peers() {
            if peer.lost.load(Relaxed) {
                missed.push(peer.name());
            } else {
                peer.write(Msg::Chat(text.clone()), None);
            }
        }
        self.push_chat(Some(self.name.clone()), true, None, text);
        if !missed.is_empty() {
            let text = format!("Por un corte, este mensaje no le llegó a: {}", missed.join(", "));
            self.push_chat(None, false, None, text);
        }
    }

    /// Le escribe solo a `id`, por su conexión directa: el resto de la sala no lo recibe.
    pub fn say_to(&self, id: EndpointId, text: &str) {
        let text = clean(text, MAX_CHAT);
        let peer = self.live().into_iter().find(|p| p.id == id && p.knows_private());
        if let Some(peer) = peer.filter(|_| !text.is_empty()) {
            peer.write(Msg::Private(text.clone()), Some(id));
            self.push_chat(Some(self.name.clone()), true, Some(id), text);
        }
    }

    pub fn whispered(&self) -> BTreeMap<EndpointId, String> {
        self.whisper.lock().unwrap().clone()
    }

    /// Agrega o saca a alguien de los que oyen los susurros.
    pub fn toggle_whisper(&self, id: EndpointId, name: &str) {
        let mut whisper = self.whisper.lock().unwrap();
        if whisper.remove(&id).is_none() {
            whisper.insert(id, name.to_owned());
        }
    }

    pub fn stop_whispering(&self) {
        self.whisper.lock().unwrap().clear();
    }

    /// Quiénes oyen lo que se dice ahora, o `None` si es toda la sala.
    pub fn whispering_to(&self) -> Audience {
        let whisper = self.whisper.lock().unwrap();
        let on = !self.mic.whisper_by_key.load(Relaxed) || self.mic.whisper.load(Relaxed);
        (on && !whisper.is_empty()).then(|| whisper.keys().copied().collect())
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Relaxed);
        self.chimes.play(if muted { Cue::Muted } else { Cue::Unmuted });
        if !muted {
            self.deafened.store(false, Relaxed);
        }
        self.broadcast_state();
    }

    /// Ensordecerse también silencia: nadie habla con quien no puede oírle.
    pub fn set_deafened(&self, deafened: bool) {
        self.deafened.store(deafened, Relaxed);
        self.muted.store(deafened, Relaxed);
        self.chimes.play(if deafened { Cue::Muted } else { Cue::Unmuted });
        self.broadcast_state();
    }

    // --- La clase ---

    pub fn hand(&self) -> Option<Instant> {
        *self.hand.lock().unwrap()
    }

    pub fn raise_hand(&self, up: bool) {
        {
            let mut hand = self.hand.lock().unwrap();
            if hand.is_some() == up {
                return;
            }
            *hand = up.then(Instant::now);
        }
        self.peers().iter().for_each(|p| p.tell_class(Msg::Hand(up.then_some(0))));
        self.changed();
    }

    /// Le baja la mano a alguien. Solo le hace caso a un admin.
    pub fn lower_hand(&self, id: EndpointId) {
        if let Some(peer) = self.peers.lock().unwrap().get(&id) {
            peer.tell_class(Msg::Lower);
        }
    }

    /// Cierra la pizarra propia o abre una vacía, que reemplaza a la que hubiera.
    pub fn set_board(&self, surface: Option<Surface>) {
        let mut desk = self.desk.lock().unwrap();
        if surface.is_none() && desk.board.is_none() {
            return;
        }
        // Lo que ya se le estaba mandando a alguien era de la anterior.
        desk.fresh.clear();
        desk.erased.clear();
        desk.board = surface.map(Board::new);
        self.peers().iter().for_each(|p| p.tell_class(Msg::Board(surface)));
        drop(desk);
        self.changed();
    }

    /// Dibuja en la pizarra propia. Devuelve si entró.
    pub fn draw(self: &Arc<Self>, piece: Piece) -> bool {
        let mut desk = self.desk.lock().unwrap();
        let Some(board) = &mut desk.board else { return false };
        if !board.add(piece.clone()) {
            return false;
        }
        match desk.fresh.last_mut().filter(|last| last.id == piece.id) {
            Some(last) => last.points.extend(piece.points),
            None => desk.fresh.push(piece),
        }
        self.send_soon(&mut desk);
        true
    }

    pub fn erase(self: &Arc<Self>, ids: &[u32]) {
        let mut desk = self.desk.lock().unwrap();
        let Some(board) = &mut desk.board else { return };
        board.erase(ids);
        desk.erased.extend(ids);
        self.send_soon(&mut desk);
    }

    /// Los demás leen hasta diez mensajes por segundo: lo que se dibuja se junta un momento.
    fn send_soon(self: &Arc<Self>, desk: &mut Desk) {
        if std::mem::replace(&mut desk.leaving, true) {
            return;
        }
        let room = self.clone();
        self.runtime.spawn(async move {
            sleep(INK).await;
            let mut desk = room.desk.lock().unwrap();
            desk.leaving = false;
            room.send_ink(&mut desk);
        });
    }

    /// Un trazo borrado no vuelve a aparecer: siempre se puede mandar primero lo dibujado.
    fn send_ink(&self, desk: &mut Desk) {
        let peers = self.peers();
        for pieces in pack(std::mem::take(&mut desk.fresh)) {
            peers.iter().for_each(|p| p.tell_class(Msg::Ink(pieces.clone())));
        }
        let erased = std::mem::take(&mut desk.erased);
        if !erased.is_empty() {
            peers.iter().for_each(|p| p.tell_class(Msg::Erase(erased.clone())));
        }
    }

    /// Lo que se ve en una clase: las pizarras de los admins. `None` es la propia.
    pub fn with_boards(&self, mut show: impl FnMut(Option<EndpointId>, &Board)) {
        let Some(me) = self.member().filter(|me| me.scope() == Scope::Education) else { return };
        if me.i_am_admin() && let Some(board) = &self.desk.lock().unwrap().board {
            show(None, board);
        }
        for peer in self.live() {
            let admin = peer.card.lock().unwrap().is_some_and(|card| me.is_admin(&card));
            if admin && let Some(board) = &*peer.board.lock().unwrap() {
                show(Some(peer.id), board);
            }
        }
    }

    // --- El grupo ---

    /// Cuántos entran en esta sala.
    pub fn capacity(&self) -> usize {
        self.group.as_ref().map_or(MAX_MEMBERS, |group| group.me.lock().unwrap().capacity(group.here))
    }

    pub fn scope(&self) -> Scope {
        self.member().map_or_else(Scope::default, |me| me.scope())
    }

    /// Lo que hay que guardar para seguir siendo la misma persona en el grupo.
    pub fn member(&self) -> Option<Membership> {
        self.group.as_ref().map(|group| group.me.lock().unwrap().clone())
    }

    /// Cambia algo del grupo y se lo cuenta a los demás. Lo que no le corresponda no hace nada.
    pub fn decide<R>(self: &Arc<Self>, change: impl FnOnce(&mut Membership) -> R) -> Option<R> {
        let done = change(&mut self.group.as_ref()?.me.lock().unwrap());
        self.obey();
        Some(done)
    }

    /// El nombre que se muestra: el que puso un admin, o con el que se creó.
    pub fn title(&self) -> String {
        self.member().and_then(|me| me.name().map(str::to_owned)).unwrap_or_else(|| self.info.name.clone())
    }

    pub fn is_admin(&self) -> bool {
        self.group.as_ref().is_some_and(|group| group.me.lock().unwrap().i_am_admin())
    }

    /// Un admin silenció a este usuario.
    pub fn is_silenced(&self) -> bool {
        self.group.as_ref().is_some_and(|group| group.muted.load(Relaxed))
    }

    /// Quiénes están en las otras salas del grupo, si se supo hace poco.
    pub fn around(&self) -> BTreeMap<u32, Seen> {
        let Some(group) = &self.group else { return BTreeMap::new() };
        let around = group.around.lock().unwrap();
        let recent = around.iter().filter(|(_, (_, at))| at.elapsed() < LOOK_AROUND * 4);
        recent.map(|(id, (seen, _))| (*id, seen.clone())).collect()
    }

    /// Si pasa solo al grupo nuevo: quien demostró quién es, no lo sacaron y tiene una versión que sabe.
    fn follows(&self, peer: &Peer) -> bool {
        let (me, card) = (self.member(), *peer.card.lock().unwrap());
        let welcome = me.zip(card).is_some_and(|(me, card)| !me.is_expelled(&card));
        welcome && [MESH, MOVING_MESH].contains(&peer.conn.alpn()) && !peer.lost.load(Relaxed)
    }

    /// Le cambia el código al grupo. Pasan los que están en esta sala; a los demás hay que dárselo.
    pub fn renew(self: &Arc<Self>) {
        let Some(group) = &self.group else { return };
        let Some(new) = self.member().filter(|_| self.moved().is_none()).and_then(|me| me.renewed()) else { return };
        for peer in self.peers().into_iter().filter(|p| self.follows(p)) {
            let _ = peer.tx.send(Msg::Moved(new.code.clone(), new.signed_scope()));
        }
        *group.moved.lock().unwrap() = Some(new);
        let room = self.clone();
        self.runtime.spawn(async move {
            sleep(FAREWELL).await; // Que alcance a llegarles.
            room.end(End::Moved).await;
        });
    }

    /// Con quién seguir en el grupo que reemplaza a este.
    pub fn moved(&self) -> Option<Membership> {
        self.group.as_ref()?.moved.lock().unwrap().clone()
    }

    /// Dos personas con el mismo nombre se distinguen por algo que ninguna elige.
    fn name_everyone(&self) {
        let peers = self.peers();
        let names: Vec<_> = peers.iter().map(|p| alike(&p.state.lock().unwrap().name)).collect();
        let mine = alike(&self.name);
        for (i, peer) in peers.iter().enumerate() {
            // Quien se cortó y vuelve con otra identidad no es otra persona.
            let there = |j: usize| j != i && names[j] == names[i] && !peers[j].lost.load(Relaxed);
            let twin = names[i] == mine || (0..peers.len()).any(there);
            let mut shown = peer.state.lock().unwrap().name.clone();
            if twin {
                let id = peer.card.lock().unwrap().unwrap_or(peer.id);
                shown = format!("{shown} #{:02X}{:02X}", id.as_bytes()[0], id.as_bytes()[1]);
            }
            *peer.shown.lock().unwrap() = shown;
        }
    }

    /// Reparte lo que se sabe del grupo y lo hace cumplir en este equipo.
    fn obey(self: &Arc<Self>) {
        let Some(group) = &self.group else { return };
        let me = group.me.lock().unwrap().clone();
        group.revision.fetch_add(1, Relaxed);
        group.stirred.notify_one();
        for peer in self.peers() {
            peer.tell(Msg::Book(me.book()));
            self.judge(&peer, &me);
        }
        group.muted.store(me.is_muted(&me.me()), Relaxed);
        let reason = if me.is_expelled(&me.me()) {
            Some(End::Expelled)
        } else {
            (group.here != MAIN && me.subgroup(group.here).is_none()).then_some(End::Removed)
        };
        if let Some(reason) = reason.filter(|_| !self.is_over()) {
            let room = self.clone();
            self.runtime.spawn(async move {
                sleep(FAREWELL / 4).await; // Que alcance a salir lo que se acaba de repartir.
                room.end(reason).await;
            });
        }
        self.changed();
    }

    /// Lo que decidieron los admins sobre `peer`.
    fn judge(self: &Arc<Self>, peer: &Arc<Peer>, me: &Membership) {
        let Some(card) = *peer.card.lock().unwrap() else { return };
        peer.silenced.store(me.is_muted(&card), Relaxed);
        if !me.is_expelled(&card) {
            return;
        }
        let (room, peer) = (self.clone(), peer.clone());
        self.runtime.spawn(async move {
            sleep(FAREWELL).await;
            let current = |peers: &BTreeMap<EndpointId, Arc<Peer>>| peers.get(&peer.id).is_some_and(|p| Arc::ptr_eq(p, &peer));
            let still = room.member().is_some_and(|me| me.is_expelled(&card));
            {
                let mut peers = room.peers.lock().unwrap();
                if !still || !current(&peers) {
                    return;
                }
                peers.remove(&peer.id); // Antes de cerrar: si no, parecería un corte y se lo esperaría.
            }
            peer.conn.close(REJECTED, b"");
            room.video.remove_viewer(peer.id);
            room.extra.remove_viewer(peer.id);
            room.name_everyone();
            let name = peer.name();
            room.push_chat(None, false, None, format!("Un admin sacó a {name}"));
            room.broadcast_state();
            room.settle_door(false);
        });
    }

    /// Pregunta cada tanto quiénes están en las otras salas. Lo hace uno solo y se lo cuenta al resto.
    async fn keep_looking(self: Arc<Self>) {
        let Some(group) = &self.group else { return };
        let mut wait = Duration::from_secs(2);
        loop {
            tokio::select! {
                _ = sleep(wait) => {}
                // Un momento para que termine de entrar.
                _ = group.stirred.notified() => sleep(Duration::from_secs(3)).await,
                _ = self.ep.closed() => return,
            }
            wait = LOOK_AROUND;
            if self.live().iter().any(|p| p.knows_groups() && p.id < self.ep.id()) {
                continue;
            }
            let me = group.me.lock().unwrap().clone();
            // A los del que se acaba de borrar hay que avisarles.
            let gone = self.around().into_iter().filter(|(id, seen)| seen.count() > 0 && me.subgroup(*id).is_none());
            let mut others: HashSet<_> = me.subgroups().into_iter().map(|(id, _)| id).collect();
            others.extend(gone.map(|(id, _)| id).chain([MAIN]));
            others.remove(&group.here);
            let mut asked = tokio::task::JoinSet::new();
            for id in others {
                let (room, me) = (self.clone(), me.clone());
                asked.spawn(async move {
                    let known = room.group.as_ref()?.keys.lock().unwrap().get(&id).cloned();
                    let keys = match known {
                        Some(keys) => keys,
                        None => derive(&me.room_code(id)).await,
                    };
                    room.group.as_ref()?.keys.lock().unwrap().insert(id, keys.clone());
                    let here = Some((room.group.as_ref()?.here, room.present()));
                    Some((id, look(&room.ep, &keys, me.book(), here).await))
                });
            }
            let mut news = Vec::new();
            while let Some(answer) = asked.join_next().await {
                let Ok(Some((id, answer))) = answer else { continue };
                // Si no contesta nadie, no hay nadie.
                let (seen, book) = answer.unwrap_or_default();
                self.learn(book);
                news.push((id, seen));
            }
            self.pass_around(news);
        }
    }

    /// Quiénes están en esta sala.
    fn present(&self) -> Seen {
        let others = self.live().into_iter().map(|p| p.state.lock().unwrap().name.clone());
        Seen { names: [self.name.clone()].into_iter().chain(others).collect(), unnamed: 0 }
    }

    fn pass_around(&self, news: Vec<(u32, Seen)>) {
        if !news.is_empty() {
            self.peers().iter().for_each(|p| p.tell(Msg::Around(news.clone())));
            self.saw_around(news);
        }
    }

    fn saw_around(&self, news: Vec<(u32, Seen)>) {
        let Some(group) = &self.group else { return };
        let news = news.into_iter().take(crate::group::MAX_SUBGROUPS + 1);
        group.around.lock().unwrap().extend(news.map(|(id, seen)| (id, (seen.cleaned(), Instant::now()))));
        self.changed();
    }

    fn learn(self: &Arc<Self>, book: Book) {
        let learned = |group: &Group| group.me.lock().unwrap().learn(book);
        if self.group.as_ref().is_some_and(learned) {
            self.obey();
        }
    }

    // --- Salir ---

    pub async fn leave(&self) {
        self.shut(LEFT).await;
    }

    /// Solo tiene efecto si la pide quien creó la sala.
    pub async fn close_for_everyone(&self) {
        self.shut(if self.is_creator() { ROOM_CLOSED } else { LEFT }).await;
    }

    // --- Voz ---

    pub fn peers(&self) -> Vec<Arc<Peer>> {
        self.peers.lock().unwrap().values().cloned().collect()
    }

    pub fn gain(&self, peer: &Peer) -> f32 {
        self.gains.lock().unwrap().get(&*peer.shown.lock().unwrap()).copied().unwrap_or(1.0)
    }

    /// Se llama desde el hilo de audio: no bloquea ni espera a la red.
    pub fn send_voice(&self, seq: u32, opus: &[u8], to: &Audience) {
        let Some(to) = to else { return self.send_audio(VOICE, seq, opus, |_| true) };
        self.send_audio(WHISPER, seq, opus, |p| to.contains(&p.id) && p.knows_private());
        self.send_audio(VOICE, seq, opus, |p| to.contains(&p.id) && !p.knows_private());
    }

    /// El sonido de mi transmisión, solo a quienes la miran.
    pub fn send_sound(&self, seq: u32, opus: &[u8]) {
        self.send_audio(SOUND, seq, opus, |p| self.video.is_viewer(p.id));
    }

    fn send_audio(&self, kind: u8, seq: u32, opus: &[u8], to: impl Fn(&Peer) -> bool) {
        let packet = bytes::Bytes::from([&[kind], &seq.to_le_bytes()[..], opus].concat());
        for peer in self.peers().iter().filter(|p| to(p)) {
            let _ = peer.conn.send_datagram(packet.clone());
        }
    }

    // --- Video ---

    pub fn set_sharing(&self, size: Option<Size>) {
        if std::mem::replace(&mut *self.sharing.lock().unwrap(), size) != size {
            self.broadcast_state();
        }
    }

    pub fn is_sharing(&self, extra: bool) -> bool {
        if extra { self.streams.lock().unwrap().1.is_some() } else { self.sharing.lock().unwrap().is_some() }
    }

    /// Si la transmisión principal es la cámara. Las versiones viejas la ven como una pantalla.
    pub fn set_camera(&self, camera: bool) {
        self.set_streams(|streams| streams.0 = camera);
    }

    pub fn set_extra(&self, size: Option<Size>) {
        self.set_streams(|streams| streams.1 = size);
    }

    fn set_streams(&self, change: impl FnOnce(&mut (bool, Option<Size>))) {
        let (old, new) = {
            let mut streams = self.streams.lock().unwrap();
            let old = *streams;
            change(&mut streams);
            (old, *streams)
        };
        if old != new {
            self.peers().iter().for_each(|p| p.tell(Msg::Streams { camera: new.0, extra: new.1 }));
            self.changed();
        }
    }

    /// Dónde están los que miran la transmisión principal de cada uno, o la segunda.
    pub fn video_of(&self, extra: bool) -> &Video {
        if extra { &self.extra } else { &self.video }
    }

    pub fn ask_to_watch(&self, feed: Feed, watch: bool) {
        if let Some(peer) = self.peers.lock().unwrap().get(&feed.from) {
            if feed.extra {
                peer.tell(Msg::WatchExtra(watch));
            } else {
                let _ = peer.tx.send(Msg::Watch(watch));
            }
        }
    }

    pub fn changed(&self) {
        (self.notify)();
    }

    // --- Malla ---

    fn state(&self) -> State {
        State {
            name: self.name.clone(),
            muted: self.muted.load(Relaxed),
            deafened: self.deafened.load(Relaxed),
            door: self.has_door.load(Relaxed),
            sharing: *self.sharing.lock().unwrap(),
            addr: self.ep.addr(),
            members: self.live().iter().map(|p| p.addr()).collect(),
        }
    }

    /// En una sala grande la lista entera es casi todo el aviso, y va a todos cada vez que cambia algo:
    /// ahí se nombra solo a los recién llegados. Entera va al conectarse y de vez en cuando.
    fn news(&self) -> State {
        let mut state = self.state();
        let live = self.live();
        if live.len() >= MAX_MEMBERS {
            state.members = live.iter().filter(|p| p.since.elapsed() < HANDSHAKE).map(|p| p.addr()).collect();
        }
        state
    }

    fn is_over(&self) -> bool {
        self.over.load(Relaxed)
    }

    fn live(&self) -> Vec<Arc<Peer>> {
        self.peers().into_iter().filter(|p| !p.lost.load(Relaxed)).collect()
    }

    fn is_linked(&self, id: EndpointId) -> bool {
        self.peers.lock().unwrap().get(&id).is_some_and(|p| !p.lost.load(Relaxed))
    }

    fn broadcast_state(&self) {
        self.spread(self.news());
    }

    fn spread(&self, state: State) {
        for peer in self.peers() {
            let _ = peer.tx.send(Msg::State(state.clone()));
        }
        self.changed();
    }

    fn hello(&self, role: &str, to: EndpointId) -> Hello {
        Hello {
            proof: self.keys.proof(role, self.ep.id(), to),
            state: self.state(),
        }
    }

    fn check(&self, hello: &Hello, role: &str, from: EndpointId) -> Result<()> {
        ensure!(self.keys.verify(hello.proof, role, from, self.ep.id()), "no conoce el código");
        ensure!(hello.state.addr.id == from, "la dirección no es suya");
        Ok(())
    }

    async fn greet(self: &Arc<Self>, incoming: Incoming) -> Result<()> {
        // Lo que falla antes de identificarse no es una persona: son restos del servidor de iroh
        // que averigua la dirección pública.
        let Ok(conn) = incoming.await else { return Ok(()) };
        let id = conn.remote_id();
        if conn.alpn() == update::ALPN {
            let known = self.is_linked(id);
            tokio::spawn(self.clone().answer_versions(conn, self.ep.id(), known));
            return Ok(());
        }
        let (mut send, mut recv) = conn.accept_bi().await?;
        let hello: Hello = read(&mut recv).await?;
        if let Err(e) = self.check(&hello, "llama", id) {
            conn.close(REJECTED, b"");
            return Err(e);
        }
        write(&mut send, &self.hello("atiende", id)).await?;
        self.add_peer(conn, hello, send, recv);
        Ok(())
    }

    /// Conecta con un miembro. Devuelve si al terminar hay enlace.
    async fn dial(self: &Arc<Self>, addr: EndpointAddr) -> bool {
        let id = addr.id;
        if id == self.ep.id() || self.is_linked(id) {
            return true;
        }
        if self.is_over() || !self.dialing.lock().unwrap().insert(id) {
            return false;
        }
        let result = timeout(HANDSHAKE, async {
            let options = ConnectOptions::new().with_additional_alpns([MOVING_MESH, GROUP_MESH, PRIVATE_MESH, OLD_MESH].map(<[u8]>::to_vec).to_vec());
            let conn = self.ep.connect_with_opts(addr, MESH, options).await?.await?;
            let (mut send, mut recv) = conn.open_bi().await?;
            write(&mut send, &self.hello("llama", id)).await?;
            let hello: Hello = read(&mut recv).await?;
            self.check(&hello, "atiende", id)?;
            self.add_peer(conn, hello, send, recv);
            anyhow::Ok(())
        })
        .await
        .context("tiempo agotado")
        .flatten();
        self.dialing.lock().unwrap().remove(&id);
        if let Err(e) = &result {
            log(format_args!("no se pudo conectar con {}: {e:#}", id.fmt_short()));
        }
        result.is_ok()
    }

    fn add_peer(self: &Arc<Self>, conn: Connection, hello: Hello, mut send: SendStream, recv: RecvStream) {
        let id = conn.remote_id();
        let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
        let mut state = hello.state;
        state.name = clean(&state.name, MAX_NAME);
        let peer = Arc::new(Peer {
            id,
            conn: conn.clone(),
            since: Instant::now(),
            tx,
            shown: Mutex::new(state.name.clone()),
            state: Mutex::new(state),
            lost: false.into(),
            voice: Mutex::new(Jitter::new(opus::Channels::Mono)),
            sound: Mutex::new(Jitter::new(opus::Channels::Stereo)),
            speaking: false.into(),
            whispers: false.into(),
            wrote: Default::default(),
            photo: Default::default(),
            card: Default::default(),
            silenced: false.into(),
            streams: Default::default(),
            hand: Default::default(),
            board: Default::default(),
        });
        let capacity = self.capacity();
        let returning = {
            let mut peers = self.peers.lock().unwrap();
            if self.is_over() || (peers.len() >= capacity - 1 && !peers.contains_key(&id)) {
                conn.close(REJECTED, b"");
                return;
            }
            let old = peers.insert(id, peer.clone());
            if let Some(old) = &old {
                // Hasta que vuelva a mandar la suya, para que no parpadee la inicial.
                *peer.photo.lock().unwrap() = old.photo.lock().unwrap().clone();
                old.conn.close(REPLACED, b"");
            }
            old.is_some()
        };
        self.name_everyone();
        if !returning {
            self.passed_by(format!("{} entró", peer.name()), Cue::Joined);
            self.group.iter().for_each(|group| group.stirred.notify_one());
        }

        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write(&mut send, &msg).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(self.clone().read_messages(peer.clone(), recv));
        tokio::spawn({
            let (conn, peer) = (conn.clone(), peer.clone());
            async move {
                while let Ok(packet) = conn.read_datagram().await {
                    let Some((&[kind, ref seq @ ..], opus)) = packet.split_first_chunk::<5>() else { continue };
                    let jitter = match kind {
                        VOICE | WHISPER if peer.silenced.load(Relaxed) => continue,
                        VOICE | WHISPER => {
                            peer.whispers.store(kind == WHISPER, Relaxed);
                            &peer.voice
                        }
                        SOUND => &peer.sound,
                        _ => continue,
                    };
                    jitter.lock().unwrap().push(u32::from_le_bytes(*seq), opus);
                }
            }
        });
        tokio::spawn({
            let (room, conn) = (self.clone(), conn.clone());
            async move {
                let mut pace = Pace::new(40, 5.0);
                while let Ok((answers, mut stream)) = conn.accept_bi().await {
                    pace.wait().await;
                    // Pueden ser dos a la vez: la pantalla y la cámara. Lo dice el primer byte.
                    let mut extra = [0];
                    if tells_streams(&conn) && stream.read_exact(&mut extra).await.is_err() {
                        continue;
                    }
                    let room = room.clone();
                    let receive = async move {
                        if let Err(e) = room.video_of(extra != [0]).receive(id, answers, stream).await {
                            log(format_args!("se cortó el video de {}: {e:#}", id.fmt_short()));
                        }
                    };
                    if tells_streams(&conn) { drop(tokio::spawn(receive)) } else { receive.await }
                }
            }
        });
        if let Some(group) = &self.group {
            let me = group.me.lock().unwrap();
            peer.tell(Msg::Card(me.card(self.ep.id())));
            peer.tell(Msg::Book(me.book()));
            peer.tell(Msg::Around(self.around().into_iter().collect()));
        }
        let (camera, extra) = *self.streams.lock().unwrap();
        peer.tell(Msg::Streams { camera, extra });
        if let Some(since) = self.hand() {
            peer.tell_class(Msg::Hand(Some(since.elapsed().as_secs() as u32)));
        }
        {
            let mut desk = self.desk.lock().unwrap();
            // Lo pendiente va antes: si no, le llegaría también después de la copia entera.
            self.send_ink(&mut desk);
            if let Some(board) = &desk.board {
                peer.tell_class(Msg::Board(Some(board.surface)));
                board.messages().into_iter().for_each(|pieces| peer.tell_class(Msg::Ink(pieces)));
            }
        }
        // Si volvió tras un corte, se retoma lo que se estaba viendo.
        for extra in [false, true] {
            if self.video_of(extra).is_watching(id) {
                self.ask_to_watch(Feed { from: id, extra }, true);
            }
        }
        tokio::spawn(self.clone().tell_version(conn, peer.clone()));
        tokio::spawn(self.clone().watch(id, peer));
        self.broadcast_state();
        self.settle_door(false);
    }

    async fn read_messages(self: Arc<Self>, peer: Arc<Peer>, mut recv: RecvStream) {
        let mut pace = Pace::new(100, 10.0);
        loop {
            let msg = read(&mut recv).await;
            pace.wait().await;
            match msg {
                Ok(msg @ (Msg::Chat(_) | Msg::Private(_))) => {
                    let (text, with) = match msg {
                        Msg::Private(text) => (text, Some(peer.id)),
                        Msg::Chat(text) => (text, None),
                        _ => continue,
                    };
                    let author = peer.name();
                    let text = clean(&text, MAX_CHAT);
                    if !text.is_empty() {
                        self.push_chat(Some(author), false, with, text);
                    }
                }
                Ok(Msg::Watch(true)) => {
                    self.video.add_viewer(peer.id, peer.conn.clone());
                    self.changed();
                }
                Ok(Msg::Watch(false)) => {
                    self.video.remove_viewer(peer.id);
                    self.changed();
                }
                Ok(Msg::WatchExtra(watch)) => {
                    if watch {
                        self.extra.add_viewer(peer.id, peer.conn.clone());
                    } else {
                        self.extra.remove_viewer(peer.id);
                    }
                    self.changed();
                }
                Ok(Msg::Streams { camera, extra }) => {
                    *peer.streams.lock().unwrap() = (camera, extra);
                    self.changed();
                }
                Ok(Msg::Card(card)) => {
                    let me = self.member().filter(|me| me.is_card_of(peer.id, &card));
                    if let Some(me) = me {
                        *peer.card.lock().unwrap() = Some(card.0);
                        self.name_everyone();
                        self.judge(&peer, &me);
                        self.changed();
                    }
                }
                Ok(Msg::Book(book)) => self.learn(book),
                Ok(Msg::Moved(code, scope)) => self.follow(&peer, &code, scope).await,
                Ok(Msg::Around(news)) => self.saw_around(news),
                Ok(Msg::Hand(since)) => {
                    let was = peer.hand.lock().unwrap().is_some();
                    let ago = Duration::from_secs(since.unwrap_or_default().min(24 * 3600).into());
                    *peer.hand.lock().unwrap() = since.map(|_| Instant::now().checked_sub(ago).unwrap_or_else(Instant::now));
                    // Al llegar a una clase con manos levantadas no hay a quién avisarle de nuevo.
                    if since == Some(0) && !was && self.scope() == Scope::Education && self.is_admin() {
                        self.announce(Cue::Hand);
                    }
                    self.changed();
                }
                Ok(Msg::Lower) => {
                    let card = *peer.card.lock().unwrap();
                    if card.is_some_and(|card| self.member().is_some_and(|me| me.is_admin(&card))) {
                        self.raise_hand(false);
                    }
                }
                // Si es de un admin se mira al mostrarla: puede que todavía no se sepa que lo es.
                Ok(Msg::Board(surface)) => {
                    *peer.board.lock().unwrap() = surface.filter(|_| self.scope() == Scope::Education).map(Board::new);
                    self.changed();
                }
                Ok(Msg::Ink(pieces)) => {
                    if let Some(board) = &mut *peer.board.lock().unwrap() {
                        pieces.into_iter().for_each(|piece| _ = board.add(piece));
                    }
                    self.changed();
                }
                Ok(Msg::Erase(ids)) => {
                    if let Some(board) = &mut *peer.board.lock().unwrap() {
                        board.erase(&ids);
                    }
                    self.changed();
                }
                Ok(Msg::State(mut new)) => {
                    new.name = clean(&new.name, MAX_NAME);
                    new.addr.id = peer.id;
                    let members = std::mem::take(&mut new.members);
                    let dropped_door = {
                        let mut state = peer.state.lock().unwrap();
                        let dropped = state.door && !new.door;
                        *state = new;
                        dropped
                    };
                    self.name_everyone();
                    self.changed();
                    self.complete_mesh(members);
                    if dropped_door && self.has_door.load(Relaxed) {
                        // Hubo dos puertas con la misma identidad: la que queda se vuelve a anunciar.
                        let room = self.clone();
                        tokio::spawn(async move { room.open_door().await });
                    } else {
                        self.settle_door(false);
                    }
                }
                Err(_) => {
                    // Si ya estaba cerrado hay que conservar el motivo, que es lo que mira `watch`.
                    if peer.conn.close_reason().is_none() {
                        peer.conn.close(REPLACED, b"");
                    }
                    return;
                }
            }
        }
    }

    /// El grupo cambió de código. Solo vale si lo dice quien lo fundó.
    async fn follow(&self, from: &Peer, code: &str, scope: Option<Signed<Scope>>) {
        let (Some(group), Some(me)) = (&self.group, self.member()) else { return };
        let founder = from.card.lock().unwrap().is_some_and(|card| me.is_founder(&card));
        if founder && crate::code::normalize(code).as_deref() == Some(code) && code != me.code {
            *group.moved.lock().unwrap() = Some(me.moved_to(code.to_owned(), scope));
            self.end(End::Moved).await;
        }
    }

    fn complete_mesh(self: &Arc<Self>, members: Vec<EndpointAddr>) {
        for addr in members.into_iter().take(MAX_PEOPLE) {
            // Solo llama uno de los dos, para no cruzarse.
            if self.ep.id() > addr.id && !self.is_linked(addr.id) {
                let room = self.clone();
                tokio::spawn(async move {
                    // Lo normal es que ya se estén conectando.
                    sleep(Duration::from_secs(5)).await;
                    if !room.is_over() {
                        room.dial(addr).await;
                    }
                });
            }
        }
    }

    /// Espera el final de un enlace y decide si fue una salida o un corte.
    async fn watch(self: Arc<Self>, id: EndpointId, peer: Arc<Peer>) {
        let reason = peer.conn.closed().await;
        let current = || self.peers.lock().unwrap().get(&id).is_some_and(|p| Arc::ptr_eq(p, &peer));
        if self.is_over() || !current() {
            return;
        }
        let code = match &reason {
            ConnectionError::ApplicationClosed(close) => Some(close.error_code),
            _ => None,
        };
        let name = peer.name();
        if code == Some(ROOM_CLOSED) && self.info.kind == Kind::Room && id == self.info.creator {
            self.end(End::Closed).await;
            return;
        }
        let mut farewell = format!("{name} salió");
        if code != Some(LEFT) && code != Some(ROOM_CLOSED) {
            log(format_args!("se cortó el enlace con {}: {reason}", id.fmt_short()));
            peer.lost.store(true, Relaxed);
            peer.speaking.store(false, Relaxed);
            self.video.remove_viewer(id);
            self.extra.remove_viewer(id);
            // El corte se nota tarde: lo escrito mientras tanto pudo no llegar.
            for (with, at) in std::mem::take(&mut *peer.wrote.lock().unwrap()) {
                if at.elapsed() < IDLE {
                    let text = format!("Se cortó la conexión con {name}: quizá no recibió tu último mensaje");
                    self.push_chat(None, false, with, text);
                }
            }
            self.broadcast_state();
            self.settle_door(false);
            let deadline = Instant::now() + RECONNECT;
            while Instant::now() < deadline && !self.is_over() && current() {
                if self.ep.id() > id {
                    self.dial(peer.addr()).await;
                }
                sleep(Duration::from_secs(2)).await;
            }
            farewell = format!("{name} perdió la conexión");
        }
        if self.is_over() || !current() {
            return;
        }
        self.peers.lock().unwrap().remove(&id);
        self.newer.lock().unwrap().remove(&id);
        self.name_everyone();
        self.video.remove_viewer(id);
        self.extra.remove_viewer(id);
        self.passed_by(farewell, Cue::Left);
        self.group.iter().for_each(|group| group.stirred.notify_one());
        self.broadcast_state();
        let had_door = peer.state.lock().unwrap().door;
        self.settle_door(had_door && code == Some(LEFT));
    }

    async fn end(&self, reason: End) {
        *self.ended.lock().unwrap() = Some(reason);
        self.changed();
        self.shut(LEFT).await;
    }

    async fn shut(&self, code: VarInt) {
        self.over.store(true, Relaxed);
        for peer in self.peers() {
            peer.conn.close(code, b"");
        }
        self.chat.lock().unwrap().clear();
        let door = async {
            if let Some(door) = self.door.lock().await.take() {
                door.close().await;
            }
        };
        tokio::join!(door, self.ep.close());
        self.has_door.store(false, Relaxed);
    }

    /// Alguien entró o se fue. En una clase serían 50 avisos tapando lo que se escribe.
    fn passed_by(&self, text: String, cue: Cue) {
        if self.scope() != Scope::Education {
            self.push_chat(None, false, None, text);
            self.announce(cue);
        }
    }

    /// En una clase se entra callado, salvo quien la da.
    fn hush(&self) {
        let class = self.scope() == Scope::Education && self.capacity() > MAX_MEMBERS;
        self.muted.store(class && !self.is_admin(), Relaxed);
    }

    /// Quien no quiere oír a los demás tampoco quiere saber si entran.
    fn announce(&self, cue: Cue) {
        if !self.deafened.load(Relaxed) {
            self.chimes.play(cue);
        }
    }

    fn push_chat(&self, author: Option<String>, mine: bool, with: Option<EndpointId>, text: String) {
        let mut chat = self.chat.lock().unwrap();
        if chat.len() >= MAX_CHAT_LINES {
            chat.remove(0);
        }
        let unread = author.is_some() && !mine;
        chat.push(ChatLine { author, mine, with, unread, text, time: local_time(), drawn: None });
        drop(chat);
        self.changed();
    }

    // --- Versiones ---

    /// Cada uno le dice al otro qué versión tiene, por la conexión que ya comparten: iroh elige el
    /// camino por equipo, y una segunda conexión con el mismo desordena el de la primera.
    /// Lo que sigue por ese mismo camino son las fotos: las versiones que no las conocen no las leen.
    async fn tell_version(self: Arc<Self>, conn: Connection, peer: Arc<Peer>) {
        let addr = peer.addr();
        let tell = async {
            let mut send = conn.open_uni().await?;
            send.write_all(&update::packed_version().await).await?;
            anyhow::Ok(send.finish()?)
        };
        let hear = async {
            let mut recv = timeout(HANDSHAKE, conn.accept_uni()).await??;
            update::read_version(&mut recv).await
        };
        let heard = tokio::join!(tell, hear).1;
        if heard.is_ok() {
            tokio::spawn({
                let (room, conn) = (self.clone(), conn.clone());
                async move { room.show_photo(&conn).await }
            });
            tokio::spawn(self.clone().see_photos(conn, peer));
        }
        match heard {
            Ok(Some(version)) => self.heard(version, addr.id),
            Ok(None) => {}
            // La 0.5.0 solo lo hace por otra conexión, y espera a que llame el de mayor identidad.
            Err(_) if self.ep.id() > addr.id && self.is_linked(addr.id) => self.meet(addr).await,
            Err(_) => {}
        }
    }

    /// Manda la foto propia y vuelve a hacerlo cada vez que cambia. Sin foto va vacía.
    async fn show_photo(&self, conn: &Connection) -> Result<()> {
        let mut photo = self.photo.subscribe();
        loop {
            let latest = photo.borrow_and_update().clone();
            let mut send = conn.open_uni().await?;
            let _ = send.set_priority(-2); // Después del video, que va después de la voz y el chat.
            let _ = send.write_all(&latest).await; // Si no la quiso, igual hay que mandarle la próxima.
            let _ = send.finish();
            tokio::select! {
                changed = photo.changed() => changed?,
                e = conn.closed() => return Err(e.into()),
            }
        }
    }

    /// De a una y en el orden en que las mandó, así queda la última.
    async fn see_photos(self: Arc<Self>, conn: Connection, peer: Arc<Peer>) {
        let mut pace = Pace::new(5, 0.5);
        while let Ok(mut recv) = conn.accept_uni().await {
            pace.wait().await;
            if let Ok(bytes) = recv.read_to_end(photo::MAX_BYTES).await {
                *peer.photo.lock().unwrap() = bytes.into();
                self.changed();
            }
        }
    }

    /// Compara versiones por una conexión aparte, que es lo que entienden todas desde la 0.5.
    async fn meet(self: Arc<Self>, addr: EndpointAddr) {
        let Ok(Ok(conn)) = timeout(HANDSHAKE, self.ep.connect(addr, update::ALPN)).await else { return };
        let _ = prove(&conn, &self.keys, self.ep.id()).await;
        self.trade_versions(conn.clone()).await;
        // Un momento para que el otro también termine de preguntar.
        sleep(Duration::from_secs(5)).await;
        conn.close(LEFT, b"");
    }

    /// Contesta a cualquiera, pero solo le cree a quien está en la sala o demuestra que tiene el código:
    /// si no, un extraño podría anunciar una versión que no existe y tapar la verdadera.
    async fn answer_versions(self: Arc<Self>, conn: Connection, me: EndpointId, known: bool) {
        let from = conn.remote_id();
        let proves = async {
            let mut proof = [0; 32];
            conn.accept_uni().await?.read_exact(&mut proof).await?;
            anyhow::Ok(self.keys.verify(proof, "version", from, me))
        };
        let believe = async { known || matches!(timeout(KNOCK, proves).await, Ok(Ok(true))) };
        tokio::join!(update::serve(conn.clone()), async {
            if believe.await && let Ok(Some(version)) = update::ask(&conn).await {
                self.heard(version, from);
            }
        });
    }

    async fn trade_versions(self: Arc<Self>, conn: Connection) {
        tokio::spawn(update::serve(conn.clone()));
        if let Ok(Some(version)) = update::ask(&conn).await {
            self.heard(version, conn.remote_id());
        }
    }

    fn heard(&self, version: update::Version, from: EndpointId) {
        self.newer.lock().unwrap().insert(from, version);
        self.changed();
    }

    /// Lo que mandó `from` no servía: si hay otra versión para pedir, que sea esa.
    pub fn distrust(&self, from: EndpointId) {
        let mut newer = self.newer.lock().unwrap();
        if newer.len() > 1 {
            newer.remove(&from);
        }
    }

    /// La versión más nueva que se puede pedir. Entre iguales, a alguien con quien haya enlace.
    pub fn newer(&self) -> Option<Offer> {
        let newer = self.newer.lock().unwrap();
        let (from, version) = newer.iter().max_by_key(|(id, version)| (**version, self.is_linked(**id)))?;
        Some(Offer { version: *version, from: *from })
    }

    // --- Puerta ---

    async fn open_door(self: &Arc<Self>) -> Result<()> {
        let mut slot = self.door.lock().await;
        if let Some(old) = slot.take() {
            old.close().await;
        }
        let opened = async {
            ensure!(!self.is_over(), "la sala ya se cerró");
            #[cfg(test)]
            ensure!(!self.no_relay.load(Relaxed), "sin relay");
            let alpns: &[&[u8]] = match self.member() {
                Some(me) if me.scope() != Scope::Gaming => &[SCOPED_DOOR, update::ALPN, LOOK],
                Some(_) => &[SCOPED_DOOR, DOOR, update::ALPN, LOOK],
                None => &[SCOPED_DOOR, DOOR, update::ALPN],
            };
            let door = bind(&self.net, self.keys.door.clone(), alpns).await?;
            if let Err(e) = reachable(&self.net, &door).await {
                door.close().await;
                return Err(e);
            }
            Ok(door)
        };
        let door = opened.await.inspect_err(|_| {
            // La anterior ya se cerró: si figurara abierta, nadie volvería a tomarla.
            if self.has_door.swap(false, Relaxed) {
                self.broadcast_state();
                self.settle_door(false);
            }
        })?;
        *slot = Some(door.clone());
        self.has_door.store(true, Relaxed);
        self.offline.store(false, Relaxed);
        let room = self.clone();
        tokio::spawn(async move {
            while let Some(incoming) = door.accept().await {
                let room = room.clone();
                tokio::spawn(async move { timeout(HANDSHAKE, room.answer(incoming)).await });
            }
        });
        self.broadcast_state();
        Ok(())
    }

    async fn answer(self: Arc<Self>, incoming: Incoming) -> Result<()> {
        let conn = incoming.await?;
        if conn.alpn() == update::ALPN {
            let door = self.keys.door.public();
            tokio::spawn(self.answer_versions(conn, door, false));
            return Ok(());
        }
        let id = conn.remote_id();
        let (mut send, mut recv) = conn.accept_bi().await?;
        if conn.alpn() == LOOK {
            let question: Question = read(&mut recv).await?;
            if !self.keys.verify(question.proof, "mirar", id, self.keys.door.public()) {
                conn.close(REJECTED, b"");
                bail!("no conoce el código");
            }
            self.learn(question.book);
            self.pass_around(question.from.map(|(id, seen)| (id, seen.cleaned())).into_iter().collect());
            let book = self.member().map(|me| me.book()).unwrap_or_default();
            write(&mut send, &(self.present(), book)).await?;
            send.finish()?;
            conn.closed().await;
            return Ok(());
        }
        let knock: Knock = read(&mut recv).await?;
        if !self.keys.verify(knock.proof, "puerta", id, self.keys.door.public()) {
            conn.close(REJECTED, b"");
            bail!("no conoce el código");
        }
        let answer = self.admit(id, knock.joining);
        if conn.alpn() == SCOPED_DOOR {
            write(&mut send, &(answer, self.member().and_then(|me| me.signed_scope()))).await?;
        } else {
            write(&mut send, &answer).await?;
        }
        send.finish()?;
        conn.closed().await;
        Ok(())
    }

    fn admit(&self, id: EndpointId, joining: Option<EndpointAddr>) -> Answer {
        // En este orden: si no, quien pasa de admitido a conectado justo ahora no se cuenta.
        let capacity = self.capacity();
        let mut admitted = self.admitted.lock().unwrap();
        let peers = self.peers();
        admitted.retain(|(addr, since)| {
            since.elapsed() < HANDSHAKE * 2 && !peers.iter().any(|p| p.id == addr.id)
        });
        let members: Vec<_> = [self.ep.addr()]
            .into_iter()
            .chain(peers.iter().map(|p| p.addr()))
            .chain(admitted.iter().filter(|(addr, _)| addr.id != id).map(|(addr, _)| addr.clone()))
            .collect();
        if let Some(addr) = joining.filter(|addr| addr.id == id && id != self.ep.id()) {
            // Solo al volver a pedir entrar. Quien ya entró también llama, para ver quién atiende: si eso
            // lo borrara de acá antes de terminar de conectarse, su lugar se lo llevaría otro.
            admitted.retain(|(addr, _)| addr.id != id);
            // Quien vuelve tras una caída ya figura entre los presentes: no ocupa otro lugar.
            if members.len() >= capacity && members.iter().all(|m| m.id != id) {
                return Answer::Full;
            }
            admitted.push((addr, Instant::now()));
        }
        Answer::Welcome { holder: self.ep.id(), info: self.info.clone(), members }
    }

    /// Debe haber exactamente una puerta: si no la tiene nadie la toma el de menor identidad, y
    /// si hay dos cede el de mayor. `vacant` indica que quien la atendía se despidió.
    fn settle_door(self: &Arc<Self>, vacant: bool) {
        let me = self.ep.id();
        let room = self.clone();
        if self.has_door.load(Relaxed) {
            if self.live().iter().any(|p| p.id < me && p.state.lock().unwrap().door) {
                self.has_door.store(false, Relaxed);
                tokio::spawn(async move {
                    if let Some(door) = room.door.lock().await.take() {
                        door.close().await;
                    }
                    room.broadcast_state();
                });
            }
        } else if self.should_take_door() && !self.taking_door.swap(true, Relaxed) {
            tokio::spawn(async move {
                // Que yo no vea a quien atiende no significa que no exista: puede ser que recién
                // entro o que el que se cayó soy yo. Abrir otra le robaría la identidad.
                if (vacant || !room.someone_else_answers().await)
                    && room.should_take_door()
                    && let Err(e) = room.open_door().await
                {
                    log(format_args!("no se pudo abrir la puerta: {e:#}"));
                    room.offline.store(true, Relaxed);
                    room.changed();
                }
                room.taking_door.store(false, Relaxed);
            });
        }
    }

    fn should_take_door(&self) -> bool {
        let free = |p: &Arc<Peer>| p.id > self.ep.id() && !p.state.lock().unwrap().door;
        !self.is_over() && !self.has_door.load(Relaxed) && self.live().iter().all(free)
    }

    /// Llama a la puerta. Si atiende alguien con quien no hay enlace, se une a los suyos.
    async fn someone_else_answers(self: &Arc<Self>) -> bool {
        let alone = self.live().is_empty();
        let (holder, members) = match knock(&self.ep, &self.keys, alone).await {
            Ok((Answer::Welcome { holder, members, .. }, _)) => (holder, members),
            Ok((Answer::Full, _)) => {
                if alone {
                    self.end(End::Full).await;
                }
                return true;
            }
            Err(e) => {
                if speaks_another_version(&e) {
                    tokio::spawn(self.clone().meet(self.keys.door.public().into()));
                }
                return false;
            }
        };
        if holder == self.ep.id() {
            return false;
        }
        if !self.is_linked(holder) {
            for addr in members.into_iter().take(MAX_PEOPLE) {
                let room = self.clone();
                tokio::spawn(async move { room.dial(addr).await });
            }
        }
        true
    }

    /// Si dos amigos abren el grupo a la vez, cada uno queda con su puerta. Quien la atiende
    /// llama de vez en cuando a la suya: si contesta otro, se juntan.
    async fn keep_together(self: Arc<Self>) {
        let mut wait = Duration::from_secs(4);
        let mut told = Instant::now();
        loop {
            tokio::select! {
                _ = sleep(wait) => {}
                _ = self.ep.closed() => return,
            }
            wait = Duration::from_secs(if self.has_door.load(Relaxed) { 20 } else { 5 });
            if self.has_door.load(Relaxed) {
                self.someone_else_answers().await;
                if told.elapsed() > Duration::from_secs(60) && self.live().len() >= MAX_MEMBERS {
                    told = Instant::now();
                    self.spread(self.state()); // Por si a alguien le falta un enlace.
                }
            } else {
                self.settle_door(false);
            }
        }
    }
}

impl Peer {
    fn name(&self) -> String {
        self.shown.lock().unwrap().clone()
    }

    fn write(&self, msg: Msg, with: Option<EndpointId>) {
        self.wrote.lock().unwrap().insert(with, Instant::now());
        let _ = self.tx.send(msg);
    }

    fn knows_private(&self) -> bool {
        self.conn.alpn() != OLD_MESH
    }

    fn knows_groups(&self) -> bool {
        tells_streams(&self.conn)
    }

    fn knows_class(&self) -> bool {
        self.conn.alpn() == MESH
    }

    /// Como `tell`, para lo que se conoce desde la malla 7.
    fn tell_class(&self, msg: Msg) {
        if self.knows_class() {
            let _ = self.tx.send(msg);
        }
    }

    /// Un mensaje de los que se conocen desde la malla 5: a las anteriores no se les manda.
    fn tell(&self, msg: Msg) {
        if self.knows_groups() {
            let _ = self.tx.send(msg);
        }
    }

    fn addr(&self) -> EndpointAddr {
        self.state.lock().unwrap().addr.clone()
    }

    fn link(&self) -> Link {
        if self.lost.load(Relaxed) {
            return Link::Lost;
        }
        let paths = self.conn.paths();
        // Entre un camino y otro puede no haber ninguno elegido, y no por eso se cortó.
        let open = || paths.iter().min_by_key(|p| (p.is_relay(), p.rtt()));
        match paths.iter().find(|p| p.is_selected()).or_else(open) {
            Some(path) if path.is_relay() => Link::Relay(path.rtt()),
            Some(path) => Link::Direct(path.rtt()),
            None => Link::Lost,
        }
    }
}

async fn derive(code: &str) -> Keys {
    let code = code.to_owned();
    tokio::task::spawn_blocking(move || Keys::derive(&code)).await.expect("derivar claves no falla")
}

async fn bind(net: &Net, key: SecretKey, alpns: &[&[u8]]) -> Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .max_idle_timeout(Some(IDLE.try_into()?))
        .keep_alive_interval(Duration::from_secs(4))
        // Lo enviado y sin confirmar es retraso para el video. Alcanza para 4K a 250 ms.
        .send_window(1024 * 1024)
        // El de siempre (Cubic) llena la cola del router antes de frenar, y la voz espera ahí. Además toma
        // cada paquete que pierde el WiFi como falta de internet.
        .congestion_controller_factory(Arc::new(crate::steady::Steady))
        .build();
    let builder = match net {
        Net::Public => Endpoint::builder(presets::N0),
        #[cfg(test)]
        Net::OnlyRelay => Endpoint::builder(presets::N0).clear_ip_transports(),
        #[cfg(test)]
        Net::Local(lookup) => Endpoint::builder(presets::Minimal).address_lookup(lookup.clone()),
    };
    Ok(builder.secret_key(key).alpns(alpns.iter().map(|a| a.to_vec()).collect()).transport_config(transport).bind().await?)
}

/// Espera a que los demás puedan encontrar este equipo.
async fn reachable(net: &Net, ep: &Endpoint) -> Result<()> {
    match net {
        #[cfg(test)]
        Net::Local(lookup) => {
            lookup.set_endpoint_info(ep.addr());
        }
        _ => timeout(Duration::from_secs(10), ep.online()).await.context("sin relay")?,
    }
    Ok(())
}

async fn knock(ep: &Endpoint, keys: &Keys, joining: bool) -> Result<(Answer, Option<Signed<Scope>>)> {
    timeout(KNOCK, async {
        let door = keys.door.public();
        let conn = {
            let options = ConnectOptions::new().with_additional_alpns(vec![DOOR.to_vec()]);
            ep.connect_with_opts(door, SCOPED_DOOR, options).await?.await?
        };
        let (mut send, mut recv) = conn.open_bi().await?;
        let request = Knock {
            proof: keys.proof("puerta", ep.id(), door),
            joining: joining.then(|| ep.addr()),
        };
        write(&mut send, &request).await?;
        let answer = if conn.alpn() == SCOPED_DOOR { read(&mut recv).await? } else { (read(&mut recv).await?, None) };
        conn.close(LEFT, b"");
        Ok(answer)
    })
    .await
    .context("tiempo agotado")?
}

/// Pregunta en una puerta quiénes están, y se pone al día con lo que sabe quien atiende.
/// `from` es quiénes están en la sala desde la que se pregunta: así se enteran las dos.
async fn look(ep: &Endpoint, keys: &Keys, book: Book, from: Option<(u32, Seen)>) -> Result<(Seen, Book)> {
    let asked = timeout(KNOCK, async {
        let door = keys.door.public();
        let conn = ep.connect(door, LOOK).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write(&mut send, &Question { proof: keys.proof("mirar", ep.id(), door), book, from }).await?;
        let answer = read::<(Seen, Book)>(&mut recv).await?;
        conn.close(LEFT, b"");
        anyhow::Ok(answer)
    })
    .await
    .context("tiempo agotado")
    .flatten();
    match asked {
        // Atiende una versión anterior: solo se puede saber cuántos hay.
        Err(e) if speaks_another_version(&e) => match knock(ep, keys, false).await?.0 {
            Answer::Welcome { members, .. } => {
                Ok((Seen { names: Vec::new(), unnamed: members.len() as u32 }, Book::default()))
            }
            Answer::Full => Ok((Seen { names: Vec::new(), unnamed: MAX_MEMBERS as u32 }, Book::default())),
        },
        asked => asked.map(|(seen, book)| (seen.cleaned(), book)),
    }
}

/// Quiénes están en cada sala de un grupo al que no se entró. `None` si no hay conexión. Una sala
/// vacía tarda en saberse, así que `so_far` recibe lo que se va sabiendo.
pub async fn look_group(
    net: Net,
    member: &mut Membership,
    so_far: impl Fn(&BTreeMap<u32, Seen>, &Membership),
) -> Option<BTreeMap<u32, Seen>> {
    let ep = bind(&net, SecretKey::generate(), &[]).await.ok()?;
    let mut found = BTreeMap::new();
    // Los subgrupos que se conocen, y después los que recién se descubran al preguntar.
    loop {
        let rooms = member.subgroups().into_iter().map(|(id, _)| id).chain([MAIN]);
        let mut asked = tokio::task::JoinSet::new();
        for id in rooms.filter(|id| !found.contains_key(id)) {
            let (ep, code, book) = (ep.clone(), member.room_code(id), member.book());
            asked.spawn(async move { (id, look(&ep, &derive(&code).await, book, None).await) });
        }
        if asked.is_empty() {
            break;
        }
        while let Some(answer) = asked.join_next().await {
            let Ok((id, answer)) = answer else { continue };
            let (seen, book) = answer.unwrap_or_default();
            found.insert(id, seen);
            member.learn(book);
            so_far(&found, member);
        }
    }
    let nobody = found.values().all(|seen| seen.count() == 0);
    let online = !nobody || reachable(&net, &ep).await.is_ok();
    ep.close().await;
    online.then_some(found)
}

/// Si por esa conexión pueden venir dos videos a la vez, y cada uno empieza diciendo cuál es.
pub fn tells_streams(conn: &Connection) -> bool {
    [MESH, MOVING_MESH, GROUP_MESH].contains(&conn.alpn())
}

/// La otra punta contestó, pero no conoce este protocolo: una de las dos versiones es más nueva.
fn speaks_another_version(e: &anyhow::Error) -> bool {
    const NO_APPLICATION_PROTOCOL: u8 = 120;
    let code = e.chain().find_map(|e| match e.downcast_ref()? {
        ConnectionError::ConnectionClosed(close) => Some(close.error_code),
        ConnectionError::TransportError(e) => Some(e.code),
        _ => None,
    });
    code == Some(TransportErrorCode::crypto(NO_APPLICATION_PROTOCOL))
}

/// Demuestra que se tiene el código en una conexión de versiones. Las anteriores no leen esto.
async fn prove(conn: &Connection, keys: &Keys, me: EndpointId) -> Result<()> {
    let mut send = conn.open_uni().await?;
    send.write_all(&keys.proof("version", me, conn.remote_id())).await?;
    Ok(send.finish()?)
}

/// La versión de otro equipo, si es más nueva que esta.
async fn compare(ep: &Endpoint, keys: &Keys) -> Result<Option<update::Version>> {
    let conn = timeout(KNOCK, ep.connect(keys.door.public(), update::ALPN)).await??;
    let _ = prove(&conn, keys, ep.id()).await;
    let version = update::ask(&conn).await;
    conn.close(LEFT, b"");
    version
}

/// Descarga la versión nueva, ya comprobada.
pub async fn download(net: Net, offer: Offer, percent: &AtomicU32, moved: impl Fn()) -> Result<Vec<u8>> {
    let ep = bind(&net, SecretKey::generate(), &[]).await?;
    let file = async {
        let conn = timeout(HANDSHAKE, ep.connect(offer.from, update::ALPN)).await.context("ya no está conectado")??;
        update::fetch(&conn, percent, moved).await
    }
    .await;
    ep.close().await;
    file
}

async fn write<T: Serialize>(send: &mut SendStream, value: &T) -> Result<()> {
    let body = postcard::to_stdvec(value)?;
    ensure!(body.len() <= MAX_FRAME, "mensaje demasiado grande");
    send.write_all(&(body.len() as u32).to_le_bytes()).await?;
    send.write_all(&body).await?;
    Ok(())
}

async fn read<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    let mut len = [0; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= MAX_FRAME, "mensaje demasiado grande");
    let mut body = vec![0; len];
    recv.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}

/// Texto que llega de fuera o del teclado: sin caracteres de control y con un largo máximo.
pub fn clean(text: &str, max: usize) -> String {
    let text: String = text.chars().filter(|c| (!c.is_control() || *c == '\n') && !hides(*c)).take(max).collect();
    text.trim().to_owned()
}

/// No se ven o cambian el orden de lo que se lee: sirven para que un nombre o un link parezca otro.
fn hides(c: char) -> bool {
    matches!(c, '\u{AD}' | '\u{61C}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FEFF}')
}

/// Cómo queda un nombre al compararlo: "Ana", "ANA" y "A na" se confunden.
// shortcut: no reconoce letras iguales de otros alfabetos, como una "а" cirílica
fn alike(name: &str) -> String {
    let skipped = |c: &char| c.is_whitespace() || c.is_ascii_punctuation() || matches!(c, '\u{200C}' | '\u{200D}');
    name.to_lowercase().chars().filter(|c| !skipped(c)).collect()
}

fn offline(e: anyhow::Error) -> Fail {
    log(format_args!("sin red: {e:#}"));
    Fail::Offline
}

fn local_time() -> String {
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}", now.wHour, now.wMinute)
}

fn log(message: fmt::Arguments) {
    eprintln!("[red] {message}");
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use iroh::address_lookup::memory::MemoryLookup;

    fn silent() -> Notify {
        Arc::new(|| {})
    }

    async fn until(what: &str, check: impl Fn() -> bool) {
        let started = Instant::now();
        for _ in 0..200 {
            if check() {
                eprintln!("{what}: {:.1?}", started.elapsed());
                return;
            }
            sleep(Duration::from_millis(100)).await;
        }
        panic!("no pasó en 20 s: {what}");
    }

    fn names(room: &Room) -> Vec<String> {
        room.members().into_iter().filter(|m| m.link != Link::Lost).map(|m| m.name).collect()
    }

    fn texts(room: &Room) -> Vec<String> {
        room.with_chat(|c| c.iter().map(|l| l.text.clone()).collect())
    }

    async fn create(net: &Net, code: &str, name: &str) -> Arc<Room> {
        let room =
            Room::create(Kind::Room, "Prueba", code.to_owned(), name, net.clone(), silent()).await.unwrap();
        until("código listo", || room.entry() == Entry::Open).await;
        room
    }

    async fn join(net: &Net, code: &str, name: &str) -> Result<Arc<Room>, Fail> {
        Room::join(code.to_owned(), name, net.clone(), silent()).await
    }

    /// Se corta sin despedirse, y devuelve lo que había anotado para volver.
    async fn crash(room: &Room) -> Saved {
        let saved = serde_json::to_vec(&room.saved()).unwrap();
        room.over.store(true, Relaxed);
        if let Some(door) = room.door.lock().await.take() {
            door.close().await;
        }
        room.ep.close().await;
        serde_json::from_slice(&saved).unwrap()
    }

    /// Recorrido completo; se usa igual en local y contra la red pública.
    async fn full_story(net: Net) {
        let code = crate::code::generate();
        let started = Instant::now();
        let ana = create(&net, &code, "Ana").await;
        eprintln!("crear: {:?}", started.elapsed());
        let started = Instant::now();
        let beto = join(&net, &code, "Beto").await.unwrap();
        eprintln!("entrar: {:?}", started.elapsed());
        let carla = join(&net, &code, "  Carla\u{7} ").await.unwrap();
        assert_eq!(carla.info.name, "Prueba");
        until("malla completa", || {
            names(&ana) == ["Beto", "Carla"] && names(&beto) == ["Ana", "Carla"] && names(&carla) == ["Ana", "Beto"]
        })
        .await;

        assert_eq!(join(&net, &crate::code::generate(), "Intruso").await.err(), Some(Fail::NotFound));

        beto.say("hola a todos");
        until("chat", || [&ana, &carla].iter().all(|r| texts(r).contains(&"hola a todos".into()))).await;

        for seq in 1..=30 {
            ana.send_voice(seq, &[1, 2, 3], &None);
            sleep(Duration::from_millis(5)).await;
        }
        let voices = |room: &Room| {
            room.peers().iter().map(|p| p.voice.lock().unwrap().buffered()).sum::<usize>()
        };
        until("voz", || voices(&beto) >= 25 && voices(&carla) >= 25).await;

        // Un susurro y un mensaje privado de Ana a Beto: Carla no recibe nada.
        let id = |room: &Room, name: &str| room.members().iter().find(|m| m.name == name).unwrap().id;
        let to_beto = id(&ana, "Beto");
        ana.toggle_whisper(to_beto, "Beto");
        let (before, others) = (voices(&beto), voices(&carla));
        for seq in 31..=45 {
            ana.send_voice(seq, &[1, 2, 3], &ana.whispering_to());
            sleep(Duration::from_millis(5)).await;
        }
        until("susurro", || voices(&beto) >= before + 12).await;
        assert!(beto.members().iter().any(|m| m.name == "Ana" && m.whispers), "no se nota que es un susurro");
        ana.say_to(to_beto, "solo para ti");
        until("privado", || texts(&beto).contains(&"solo para ti".into())).await;
        beto.with_chat(|c| assert!(c.iter().any(|l| l.with == Some(ana.id()) && l.unread)));
        ana.say("para todos");
        until("después del privado", || texts(&carla).contains(&"para todos".into())).await;
        assert_eq!(voices(&carla), others, "Carla oyó el susurro");
        assert!(!texts(&carla).contains(&"solo para ti".into()), "Carla leyó el privado");
        carla.set_muted(true);
        until("silencio visible", || ana.members().iter().any(|m| m.name == "Carla" && m.muted)).await;
        eprintln!("enlaces de Ana: {:?}", ana.members().iter().map(|m| m.link).collect::<Vec<_>>());

        // Se va quien creó la sala: los demás siguen y todavía puede entrar gente.
        ana.leave().await;
        until("Ana salió", || names(&beto) == ["Carla"] && names(&carla) == ["Beto"]).await;
        until("despedida", || texts(&beto).contains(&"Ana salió".into())).await;
        until("otra puerta", || beto.has_door.load(Relaxed) != carla.has_door.load(Relaxed)).await;
        let started = Instant::now();
        let dani = join(&net, &code, "Dani").await.unwrap();
        eprintln!("entrar tras el relevo: {:?}", started.elapsed());
        until("Dani con todos", || names(&dani) == ["Beto", "Carla"] && names(&beto) == ["Carla", "Dani"]).await;
        assert!(texts(&dani).iter().all(|t| t != "hola a todos"), "el chat no se guarda para quien llega");
        for room in [beto, carla, dani] {
            room.leave().await;
            assert!(texts(&room).is_empty());
        }
        assert_eq!(join(&net, &code, "Tarde").await.err(), Some(Fail::NotFound));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn room_story() {
        full_story(Net::Local(MemoryLookup::new())).await;
    }

    /// Usa internet de verdad: `cargo test public -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn public_network_story() {
        full_story(Net::Public).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_whisper_never_opens_to_the_room() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        let carla = join(&net, &code, "Carla").await.unwrap();
        until("malla", || names(&ana).len() == 2 && names(&carla).len() == 2).await;
        let only_beto = Some([beto.id()].into());
        ana.toggle_whisper(beto.id(), "Beto");
        assert_eq!(ana.whispering_to(), only_beto);

        beto.leave().await;
        until("Beto salió", || names(&ana) == ["Carla"]).await;
        assert_eq!(ana.whispering_to(), only_beto, "se fue y la voz pasó a oírse en la sala");
        ana.send_voice(1, &[1, 2, 3], &ana.whispering_to());
        ana.say("fin");
        until("chat", || texts(&carla).contains(&"fin".into())).await;
        assert_eq!(carla.peers()[0].voice.lock().unwrap().buffered(), 0);

        // Tampoco al volver tras una caída, aunque lo haya anotado una versión sin susurros.
        let text = serde_json::to_string(&ana.saved()).unwrap();
        let saved: Saved = serde_json::from_str(&text).unwrap();
        assert_eq!(saved.whisper, [(beto.id(), "Beto".to_owned())]);
        let mut old: serde_json::Value = serde_json::from_str(&text).unwrap();
        old.as_object_mut().unwrap().remove("whisper");
        assert!(serde_json::from_value::<Saved>(old).is_ok());

        // Con tecla propia, se habla con todos hasta apretarla.
        ana.mic.whisper_by_key.store(true, Relaxed);
        assert_eq!(ana.whispering_to(), None);
        ana.mic.whisper.store(true, Relaxed);
        assert_eq!(ana.whispering_to(), only_beto);
        ana.stop_whispering();
        assert_eq!(ana.whispering_to(), None);
    }

    /// Alguien con la 0.5 corta la conexión si recibe un mensaje que no conoce.
    #[tokio::test(flavor = "multi_thread")]
    async fn older_versions_get_nothing_they_do_not_know() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ep = bind(&net, SecretKey::generate(), &[OLD_MESH, update::ALPN]).await.unwrap();
        let info = Info { name: "Prueba".into(), kind: Kind::Room, creator: ep.id() };
        let vieja = Room::start(code.clone().into(), info, derive(&code).await, ep, "Vieja", net.clone(), silent());
        vieja.settle_door(true);
        until("código listo", || vieja.entry() == Entry::Open).await;
        let ana = join(&net, &code, "Ana").await.unwrap();
        assert!(!ana.members()[0].private);
        ana.say_to(vieja.id(), "privado");
        ana.toggle_whisper(vieja.id(), "Vieja");
        ana.send_voice(1, &[1, 2, 3], &ana.whispering_to());
        ana.say("hola");
        until("chat", || texts(&vieja).contains(&"hola".into())).await;
        until("voz común", || vieja.peers()[0].voice.lock().unwrap().buffered() == 1).await;
        assert!(!vieja.members()[0].whispers && !texts(&vieja).contains(&"privado".into()));
        assert!(!texts(&ana).contains(&"privado".into()), "figura enviado y no llegó");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn creator_closes_the_room_for_everyone() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        let carla = join(&net, &code, "Carla").await.unwrap();
        until("malla", || names(&beto).len() == 2 && names(&carla).len() == 2).await;
        beto.say("secreto");
        // Quien no la creó solo puede irse.
        carla.close_for_everyone().await;
        until("Carla salió", || names(&ana) == ["Beto"]).await;
        assert!(ana.ended().is_none() && beto.ended().is_none());
        ana.close_for_everyone().await;
        until("sala cerrada", || beto.ended() == Some(End::Closed)).await;
        until("chat borrado", || texts(&beto).is_empty() && texts(&ana).is_empty()).await;
    }

    /// Lo que mandó por la red este equipo desde que está en la sala.
    pub fn sent(room: &Room) -> u64 {
        room.peers().iter().map(|p| p.conn.stats().udp_tx.bytes).sum()
    }

    pub async fn class(net: &Net) -> Vec<Arc<Room>> {
        let member = Membership::found("Clase", Scope::Education);
        let code = member.code.clone();
        let first = Room::create(Kind::Group, "Clase", member, "Profe", net.clone(), silent()).await.unwrap();
        until("código listo", || first.entry() == Entry::Open).await;
        let mut rooms = vec![first];
        // De a cinco por vez, como quien llega a clase.
        for group in (1..MAX_PEOPLE).collect::<Vec<_>>().chunks(5) {
            let joins = group.iter().map(|i| {
                let (net, code, name) = (net.clone(), code.clone(), format!("Alumno {i}"));
                tokio::spawn(async move { join(&net, &code, &name).await })
            });
            for task in joins.collect::<Vec<_>>() {
                rooms.push(task.await.unwrap().expect("no pudo entrar"));
            }
        }
        rooms
    }

    /// Una clase entera en un solo equipo: `cargo test --release fifty -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn a_class_of_fifty() {
        let net = Net::Local(MemoryLookup::new());
        let started = Instant::now();
        let mut rooms = class(&net).await;
        let code = rooms[0].code.clone();
        eprintln!("entraron {}: {:.1?}", rooms.len(), started.elapsed());
        assert!(!rooms[0].muted.load(Relaxed) && rooms[1..].iter().all(|r| r.muted.load(Relaxed)), "entran callados");
        assert!(rooms.iter().all(|r| r.scope() == Scope::Education && r.capacity() == MAX_PEOPLE));
        assert_eq!(join(&net, &code, "De más").await.err(), Some(Fail::Full));
        until("todos se ven", || rooms.iter().all(|r| names(r).len() == MAX_PEOPLE - 1)).await;
        assert_eq!(rooms.iter().filter(|r| r.has_door.load(Relaxed)).count(), 1);
        sleep(Duration::from_secs(8)).await; // Que se asiente.
        let most = rooms.iter().map(|r| sent(r)).max().unwrap();
        eprintln!("lo que más subió uno para entrar: {:.1} MB", most as f64 / 1e6);
        eprintln!("un aviso de estado: {} bytes", postcard::to_stdvec(&rooms[1].state()).unwrap().len());

        let before = sent(&rooms[1]);
        sleep(Duration::from_secs(5)).await;
        eprintln!("quieto: {:.0} kbps", (sent(&rooms[1]) - before) as f64 * 8.0 / 5e3);
        let before = sent(&rooms[1]);
        rooms[1].set_muted(false);
        until("silencio visible", || rooms.iter().all(|r| r.id() == rooms[1].id() || r.members().iter().any(|m| m.id == rooms[1].id() && !m.muted))).await;
        sleep(Duration::from_secs(1)).await;
        eprintln!("abrir el micrófono: {} KB", (sent(&rooms[1]) - before) / 1000);

        rooms[0].say("hola clase");
        until("chat", || rooms[1..].iter().all(|r| texts(r).contains(&"hola clase".into()))).await;

        // Cinco segundos de voz del profesor: a quiénes les llega.
        let before = sent(&rooms[0]);
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        let mut arrived = vec![0; rooms.len()];
        for seq in 1..=250 {
            tick.tick().await;
            rooms[0].send_voice(seq, &[7; 120], &None);
            for (i, r) in rooms.iter().enumerate().skip(1) {
                let peer = r.peers().into_iter().find(|p| p.id == rooms[0].id()).unwrap();
                arrived[i] = arrived[i].max(peer.voice.lock().unwrap().buffered());
            }
        }
        eprintln!("hablarles a 49: {:.1} Mbps de subida", (sent(&rooms[0]) - before) as f64 * 8.0 / 5e6);
        assert!(arrived[1..].iter().all(|n| *n > 0), "a alguien no le llegó la voz");

        // Se va quien tiene la puerta y se corta otro: los demás siguen y entra gente.
        let holder = rooms.iter().position(|r| r.has_door.load(Relaxed)).unwrap();
        rooms.remove(holder).leave().await;
        until("salida", || rooms.iter().all(|r| names(r).len() == MAX_PEOPLE - 2)).await;
        until("otra puerta", || rooms.iter().filter(|r| r.has_door.load(Relaxed)).count() == 1).await;
        rooms.push(join(&net, &code, "Tarde").await.unwrap());
        until("otra vez 50", || rooms.iter().all(|r| names(r).len() == MAX_PEOPLE - 1)).await;
        for room in rooms {
            room.leave().await;
        }
    }

    /// Un grupo de llamadas: entran cinco, y una versión que no conoce los ámbitos se entera de que tiene
    /// que actualizar en lugar de entrar a medias.
    #[tokio::test(flavor = "multi_thread")]
    async fn what_a_group_is_for_sets_who_fits() {
        let net = Net::Local(MemoryLookup::new());
        let member = Membership::found("Familia", Scope::Calls);
        let code = member.code.clone();
        let ana = Room::create(Kind::Group, "Familia", member, "Ana", net.clone(), silent()).await.unwrap();
        until("código listo", || ana.entry() == Entry::Open).await;
        let mut rooms = vec![ana];
        for name in ["Beto", "Caro", "Dani", "Eva"] {
            rooms.push(join(&net, &code, name).await.unwrap());
        }
        assert!(rooms.iter().all(|r| r.capacity() == 5 && !r.muted.load(Relaxed)));
        assert_eq!(join(&net, &code, "Fede").await.err(), Some(Fail::Full));
        until("los 5 se ven", || rooms.iter().all(|r| names(r).len() == 4)).await;

        let old = bind(&net, SecretKey::generate(), &[]).await.unwrap();
        let door = derive(&code).await.door.public();
        let refused = old.connect(door, DOOR).await.err().expect("la dejó pasar");
        assert!(speaks_another_version(&refused.into()));
        // Y de ahí mismo se puede enterar de cuál le falta.
        assert!(old.connect(door, update::ALPN).await.is_ok());
        old.close().await;
        for room in rooms {
            room.leave().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn asking_who_answers_does_not_give_up_the_place() {
        let net = Net::Local(MemoryLookup::new());
        let ana = create(&net, &crate::code::generate(), "Ana").await;
        let ids: Vec<EndpointId> = (0..10).map(|_| SecretKey::generate().public()).collect();
        let enter = |id: &EndpointId| ana.admit(*id, Some((*id).into()));
        assert!(ids[..9].iter().all(|id| matches!(enter(id), Answer::Welcome { .. })));
        let Answer::Welcome { members, .. } = ana.admit(ids[0], None) else { panic!("está adentro") };
        assert!(members.len() == 9 && members.iter().all(|m| m.id != ids[0]), "se llamaría a sí mismo");
        assert!(matches!(enter(&ids[9]), Answer::Full), "entró uno de más");
        assert!(matches!(enter(&ids[0]), Answer::Welcome { .. }), "volver a pedir no ocupa otro lugar");
        ana.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn eleventh_person_does_not_fit() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let mut rooms = vec![create(&net, &code, "0").await];
        // Entran todos a la vez, que es cuando se podrían colar de más.
        let joins: Vec<_> = (1..12)
            .map(|i| {
                let (net, code) = (net.clone(), code.clone());
                tokio::spawn(async move { join(&net, &code, &i.to_string()).await })
            })
            .collect();
        let mut full = 0;
        for task in joins {
            match task.await.unwrap() {
                Ok(room) => rooms.push(room),
                Err(e) => {
                    assert_eq!(e, Fail::Full);
                    full += 1;
                }
            }
        }
        assert_eq!((rooms.len(), full), (10, 2));
        // Un grupo guardado tampoco se cuela: se abre de fondo y se entera de que no hay lugar.
        let late = Room::open_group(code, "", "Tarde", net.clone(), silent()).await.unwrap();
        until("no hay lugar", || late.ended() == Some(End::Full)).await;
        until("los 10 se ven", || rooms.iter().all(|r| names(r).len() == 9)).await;
        assert_eq!(rooms.iter().filter(|r| r.has_door.load(Relaxed)).count(), 1);
        // Quien se cae conserva su lugar: vuelve enseguida, cuando los demás todavía lo cuentan.
        let fallen = rooms.iter().position(|r| !r.has_door.load(Relaxed)).unwrap();
        let saved = crash(&rooms.remove(fallen)).await;
        rooms.push(Room::resume(saved, "de vuelta", net.clone(), silent()).await.unwrap());
        until("vuelven a ser 10", || {
            assert_eq!(rooms[9].ended(), None, "la sala no lo dejó volver");
            rooms.iter().all(|r| names(r).len() == 9)
        })
        .await;
        for room in rooms {
            room.leave().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn group_opened_twice_at_once_becomes_one() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let open = |name: &'static str| {
            Room::open_group(code.clone(), "Los de siempre", name, net.clone(), silent())
        };
        let (ana, beto) = tokio::join!(open("Ana"), open("Beto"));
        let (ana, beto) = (ana.unwrap(), beto.unwrap());
        until("se encontraron", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        until("una sola puerta", || ana.has_door.load(Relaxed) != beto.has_door.load(Relaxed)).await;
        let carla = open("Carla").await.unwrap();
        until("Carla con los dos", || names(&carla) == ["Ana", "Beto"]).await;
        for room in [ana, beto, carla] {
            room.leave().await;
        }
    }

    /// Usa internet de verdad. Salir de un grupo y volver no puede dejar a nadie por el relay.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn public_coming_back_is_direct() {
        let net = Net::Public;
        let code = crate::code::generate();
        let open = |name: &'static str| Room::open_group(code.clone(), "Los de siempre", name, net.clone(), silent());
        let links = |room: &Room| room.members().iter().map(|m| format!("{} {:?}", m.name, m.link)).collect::<Vec<_>>();
        let ana = open("Ana").await.unwrap();
        until("puerta", || ana.has_door.load(Relaxed)).await;
        let mut beto = open("Beto").await.unwrap();
        for round in 0..3 {
            let started = Instant::now();
            until("juntos", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
            for _ in 0..24 {
                eprintln!("vuelta {round} a {:.1?}: Ana ve {:?}, Beto ve {:?}", started.elapsed(), links(&ana), links(&beto));
                let direct = |room: &Room| room.members().iter().all(|m| matches!(m.link, Link::Direct(_)));
                if direct(&ana) && direct(&beto) {
                    break;
                }
                sleep(Duration::from_millis(500)).await;
            }
            beto.leave().await;
            until("Beto salió", || names(&ana).is_empty()).await;
            beto = open("Beto").await.unwrap();
        }
        ana.leave().await;
        beto.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn everyone_sees_the_latest_photo() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let sees = |room: &Room, name: &str| room.members().iter().find(|m| m.name == name).unwrap().photo.to_vec();
        let ana = create(&net, &code, "Ana").await;
        let first = vec![1; 100_000];
        ana.photo.send_replace(first.clone().into());
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("la de Ana al entrar", || names(&beto) == ["Ana"] && sees(&beto, "Ana") == first).await;
        assert!(sees(&ana, "Beto").is_empty(), "Beto no tiene");
        for n in 2..=9 {
            ana.photo.send_replace(vec![n; 100_000].into());
        }
        until("la última, no una del medio", || sees(&beto, "Ana") == vec![9; 100_000]).await;
        // Tras un corte se sigue viendo, y lo que cambió mientras tanto llega igual.
        beto.peers()[0].conn.close(VarInt::from_u32(99), b"corte");
        assert_eq!(sees(&beto, "Ana").len(), 100_000);
        ana.photo.send_replace(Photo::default());
        until("se la quitó", || names(&beto) == ["Ana"] && sees(&beto, "Ana").is_empty()).await;
        // Una demasiado grande no se acepta ni corta nada.
        ana.photo.send_replace(vec![5; photo::MAX_BYTES + 1].into());
        ana.say("sigo aquí");
        until("chat", || texts(&beto).contains(&"sigo aquí".into())).await;
        ana.photo.send_replace(vec![6; 10].into());
        until("la siguiente", || sees(&beto, "Ana") == [6; 10]).await;
        ana.leave().await;
        beto.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_dropped_link_comes_back() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("juntos", || names(&ana) == ["Beto"]).await;
        let old = ana.peers()[0].conn.stable_id();
        ana.peers()[0].conn.close(VarInt::from_u32(99), b"corte");
        until("enlace nuevo", || {
            names(&ana) == ["Beto"] && names(&beto) == ["Ana"] && ana.peers()[0].conn.stable_id() != old
        })
        .await;
        ana.say("sigo aquí");
        until("chat tras el corte", || texts(&beto).contains(&"sigo aquí".into())).await;
        assert!(texts(&beto).iter().all(|t| !t.contains("salió") && !t.contains("perdió")));
        ana.leave().await;
        beto.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_message_lost_in_a_cut_is_noticed() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("juntos", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        ana.say("a todos");
        ana.say_to(beto.id(), "solo a Beto");
        let notices = |with| {
            let ours = |l: &&ChatLine| l.author.is_none() && l.text.contains("corte") | l.text.contains("cortó");
            ana.with_chat(|c| c.iter().filter(ours).filter(|l| l.with == with).map(|l| l.text.clone()).collect::<Vec<_>>())
        };
        let private = Some(beto.id());
        assert!(notices(None).is_empty() && notices(private).is_empty(), "sin cortes no avisa nada");
        crash(&beto).await;
        until("avisa lo dudoso en cada chat", || notices(None).len() == 1 && notices(private).len() == 1).await;
        ana.say("durante el corte");
        assert_eq!(notices(None)[1..], ["Por un corte, este mensaje no le llegó a: Beto"]);
        ana.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_door_that_cannot_reopen_is_not_taken_for_open() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("juntos", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        // Se queda sin internet justo cuando la vuelve a abrir.
        ana.no_relay.store(true, Relaxed);
        assert!(ana.open_door().await.is_err());
        assert!(!ana.has_door.load(Relaxed), "figura abierta sin estarlo");
        ana.no_relay.store(false, Relaxed);
        until("vuelve a haber una puerta", || ana.has_door.load(Relaxed) != beto.has_door.load(Relaxed)).await;
        let carla = join(&net, &code, "Carla").await.unwrap();
        until("Carla con los dos", || names(&carla) == ["Ana", "Beto"]).await;
        for room in [ana, beto, carla] {
            room.leave().await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_crashed_app_comes_back_as_the_same_person() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("juntos", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        ana.set_deafened(true);
        // Se cae quien creó la sala y atendía la puerta.
        let saved = crash(&ana).await;
        until("Beto nota el corte", || names(&beto).is_empty()).await;

        let ana = Room::resume(saved, "Ana", net.clone(), silent()).await.unwrap();
        until("juntos de nuevo", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        assert!(ana.is_creator(), "sigue pudiendo cerrar la sala");
        until("sigue en silencio", || beto.members().iter().all(|m| m.muted && m.deafened)).await;
        assert!(texts(&beto).iter().all(|t| !t.contains("salió") && !t.contains("perdió")));
        until("una sola puerta", || ana.has_door.load(Relaxed) != beto.has_door.load(Relaxed)).await;
        let carla = join(&net, &code, "Carla").await.unwrap();
        until("Carla con los dos", || names(&carla) == ["Ana", "Beto"]).await;
        ana.close_for_everyone().await;
        until("sala cerrada", || beto.ended() == Some(End::Closed)).await;
        carla.leave().await;
    }

    async fn open(net: &Net, member: Membership, name: &str) -> Result<Arc<Room>, Fail> {
        Room::open_group(member, "Los de siempre", name, net.clone(), silent()).await
    }

    /// Un grupo de Ana, con Beto y Carla adentro.
    async fn group_of_three(net: &Net) -> [Arc<Room>; 3] {
        let member = Membership::found("Los de siempre", Scope::Gaming);
        let code = member.code.clone();
        let ana = Room::create(Kind::Group, "Los de siempre", member, "Ana", net.clone(), silent()).await.unwrap();
        until("código listo", || ana.entry() == Entry::Open).await;
        let beto = join(net, &code, "Beto").await.unwrap();
        let carla = join(net, &code, "Carla").await.unwrap();
        let all = [ana, beto, carla];
        until("se conocen", || {
            all.iter().all(|r| r.members().len() == 2 && r.members().iter().all(|m| m.card.is_some()))
        })
        .await;
        until("saben quién administra", || all.iter().all(|r| r.member().unwrap().has_admin())).await;
        assert_eq!([0, 1, 2].map(|i| all[i].is_admin()), [true, false, false]);
        all
    }

    fn at(room: &Room, id: u32) -> Membership {
        let mut member = room.member().unwrap();
        member.here = id;
        member
    }

    fn card(room: &Room) -> PublicKey {
        room.member().unwrap().me()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_subgroup_is_a_room_of_its_own() {
        let net = Net::Local(MemoryLookup::new());
        let [ana, beto, carla] = group_of_three(&net).await;
        assert_eq!(beto.decide(|me| me.create_subgroup("Colados")), Some(None), "solo un admin");
        let id = ana.decide(|me| me.create_subgroup("PoE 2")).flatten().unwrap();
        until("todos lo ven", || {
            [&beto, &carla].iter().all(|r| r.member().unwrap().subgroups() == [(id, "PoE 2".into())])
        })
        .await;

        let (to_sub, outside) = (at(&beto, id), Membership::from(ana.code.clone()));
        beto.leave().await;
        let beto = open(&net, to_sub, "Beto").await.unwrap();
        until("la puerta del subgrupo", || beto.entry() == Entry::Open).await;
        let to_sub = at(&carla, id);
        carla.leave().await;
        let carla = open(&net, to_sub, "Carla").await.unwrap();
        until("juntos en el subgrupo", || names(&beto) == ["Carla"] && names(&carla) == ["Beto"]).await;
        assert_eq!(beto.code, ana.code, "el código que se comparte es siempre el del grupo");
        carla.say("solo para el subgrupo");
        until("chat del subgrupo", || texts(&beto).contains(&"solo para el subgrupo".into())).await;
        assert!(names(&ana).is_empty() && !texts(&ana).contains(&"solo para el subgrupo".into()));

        // Desde cada sala se ve quiénes están en la otra.
        let seen = |room: &Room, id: u32| room.around().get(&id).map(|seen| seen.names.clone()).unwrap_or_default();
        until("Ana ve el subgrupo", || {
            let mut names = seen(&ana, id);
            names.sort();
            names == ["Beto", "Carla"]
        })
        .await;
        until("Beto y Carla ven a Ana", || seen(&beto, MAIN) == ["Ana"] && seen(&carla, MAIN) == ["Ana"]).await;

        // Y también sin entrar, con solo el código del grupo: descubre el subgrupo al preguntar.
        let mut outside = outside;
        let found = look_group(net.clone(), &mut outside, |_, _| {}).await.unwrap();
        assert_eq!(found[&MAIN], Seen { names: vec!["Ana".into()], unnamed: 0 });
        assert_eq!(found[&id].count(), 2);
        assert_eq!(outside.subgroups(), [(id, "PoE 2".into())]);

        // Una caída no saca del subgrupo.
        let saved = crash(&beto).await;
        let beto = Room::resume(saved, "Beto", net.clone(), silent()).await.unwrap();
        assert_eq!(beto.group.as_ref().unwrap().here, id);
        until("Beto volvió", || names(&beto) == ["Carla"] && names(&carla) == ["Beto"]).await;

        // Al borrarlo, quienes estaban se enteran por la otra sala.
        ana.decide(|me| me.remove_subgroup(id));
        until("se borró", || beto.ended() == Some(End::Removed) && carla.ended() == Some(End::Removed)).await;
        ana.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_an_admin_decides_is_obeyed() {
        let net = Net::Local(MemoryLookup::new());
        let [ana, beto, carla] = group_of_three(&net).await;
        let heard = |room: &Room, from: &Room| {
            let peer = room.peers().into_iter().find(|p| p.id == from.id()).unwrap();
            peer.voice.lock().unwrap().buffered()
        };

        // Quien no es admin no puede nada.
        beto.decide(|me| me.set_muted(card(&carla), "Carla", true));
        beto.decide(|me| me.set_expelled(card(&ana), "Ana", true));
        beto.decide(|me| me.rename("De Beto"));
        ana.decide(|me| me.rename("De Ana"));
        until("el nombre", || beto.title() == "De Ana" && carla.title() == "De Ana").await;
        assert!(!carla.is_silenced() && ana.ended().is_none());

        ana.decide(|me| me.set_muted(card(&beto), "Beto", true));
        until("Beto silenciado", || beto.is_silenced()).await;
        until("Carla lo sabe", || carla.member().unwrap().is_muted(&card(&beto))).await;
        beto.send_voice(1, &[1, 2, 3], &None); // Como si su programa no hiciera caso.
        beto.say("me silenciaron");
        until("el chat sigue", || texts(&carla).contains(&"me silenciaron".into())).await;
        assert_eq!(heard(&carla, &beto), 0, "se oye a quien silenciaron");
        ana.decide(|me| me.set_muted(card(&beto), "Beto", false));
        until("Beto con voz", || !beto.is_silenced() && !carla.member().unwrap().is_muted(&card(&beto))).await;
        beto.send_voice(2, &[1, 2, 3], &None);
        until("se lo oye", || heard(&carla, &beto) == 1).await;

        // Quien fundó el grupo nombra a otra admin, y ella saca a Beto.
        ana.decide(|me| me.set_admin(card(&carla), "Carla", true));
        until("Carla es admin", || carla.is_admin()).await;
        let back = beto.member().unwrap();
        // Como la ventana, que no está en un hilo de la red.
        let (admin, who) = (carla.clone(), card(&beto));
        let window = std::thread::spawn(move || admin.decide(|me| me.set_expelled(who, "Beto", true)));
        window.join().unwrap();
        until("Beto afuera", || beto.ended() == Some(End::Expelled)).await;
        until("ya no figura", || names(&ana) == ["Carla"] && names(&carla) == ["Ana"]).await;
        assert_eq!(open(&net, beto.member().unwrap(), "Beto").await.err(), Some(Fail::Expelled));

        // Con una copia de antes entra, pero dura lo que tardan en verlo.
        let again = open(&net, back.clone(), "Beto").await.unwrap();
        until("otra vez afuera", || again.ended() == Some(End::Expelled)).await;

        // Lo dejan volver mientras no está, y se entera al intentarlo.
        let expelled = again.member().unwrap();
        ana.decide(|me| me.set_expelled(card(&beto), "Beto", false));
        let beto = open(&net, expelled, "Beto").await.unwrap();
        until("Beto volvió", || names(&ana) == ["Beto", "Carla"] && names(&beto) == ["Ana", "Carla"]).await;
        for room in [ana, beto, carla] {
            room.leave().await;
        }
    }

    /// Con quien tiene la 0.8 todo sigue como antes: ni se entera de los grupos, ni corta.
    #[tokio::test(flavor = "multi_thread")]
    async fn groups_go_on_with_people_who_have_not_updated() {
        let net = Net::Local(MemoryLookup::new());
        let member = Membership::found("Los de siempre", Scope::Gaming);
        let code = member.code.clone();
        // Sin grupo, su puerta es como la de antes: tampoco sabe decir quiénes están.
        let ep = bind(&net, SecretKey::generate(), &[PRIVATE_MESH, OLD_MESH, update::ALPN]).await.unwrap();
        let info = Info { name: "Los de siempre".into(), kind: Kind::Room, creator: SecretKey::generate().public() };
        let vieja = Room::start(code.clone().into(), info, derive(&code).await, ep, "Vieja", net.clone(), silent());
        vieja.settle_door(true);
        until("código listo", || vieja.entry() == Entry::Open).await;
        let mut outside = member.clone();
        let found = look_group(net.clone(), &mut outside, |_, _| {}).await.unwrap();
        assert_eq!(found[&MAIN], Seen { names: vec![], unnamed: 1 });

        let ana = open(&net, member, "Ana").await.unwrap();
        until("juntas", || names(&ana) == ["Vieja"] && names(&vieja) == ["Ana"]).await;
        assert!(ana.members()[0].card.is_none() && ana.members()[0].private);
        ana.decide(|me| me.create_subgroup("PoE 2"));
        ana.set_sharing(Some((1920, 1080)));
        ana.set_camera(true);
        ana.set_extra(Some((1280, 720)));
        ana.say("hola");
        until("chat", || texts(&vieja).contains(&"hola".into())).await;
        until("ve la pantalla", || vieja.members()[0].sharing.is_some()).await;
        assert!(vieja.members()[0].link != Link::Lost && vieja.members()[0].extra.is_none());
        ana.leave().await;
        vieja.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn knowing_the_address_is_not_enough() {
        let net = Net::Local(MemoryLookup::new());
        let ana = create(&net, &crate::code::generate(), "Ana").await;
        let ep = bind(&net, SecretKey::generate(), &MESHES).await.unwrap();
        let wrong = Keys::derive(&crate::code::generate());
        for (target, role, alpn) in
            [(ana.ep.id(), "llama", MESH), (ana.keys.door.public(), "puerta", DOOR)]
        {
            let conn = ep.connect(target, alpn).await.unwrap();
            let (mut send, mut recv) = conn.open_bi().await.unwrap();
            let proof = wrong.proof(role, ep.id(), target);
            if alpn == MESH {
                let state = State {
                    name: "X".into(),
                    muted: false,
                    deafened: false,
                    door: false,
                    sharing: None,
                    addr: ep.addr(),
                    members: vec![],
                };
                write(&mut send, &Hello { proof, state }).await.unwrap();
                assert!(read::<Hello>(&mut recv).await.is_err());
            } else {
                write(&mut send, &Knock { proof, joining: Some(ep.addr()) }).await.unwrap();
                assert!(read::<Answer>(&mut recv).await.is_err());
            }
        }
        assert!(ana.members().is_empty());
        ana.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_newer_version_travels_between_friends() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        until("los dos se enteran", || ana.newer().is_some() && beto.newer().is_some()).await;
        let offer = beto.newer().unwrap();
        assert_eq!(offer, Offer { version: update::tests::NEW, from: ana.id() });
        let file = download(net.clone(), offer, &AtomicU32::new(0), || ()).await.unwrap();
        assert!(file == update::tests::program(update::tests::NEW));
        // Si se va quien la tenía, se le pide a otro; y si no queda nadie, no se ofrece.
        let carla = join(&net, &code, "Carla").await.unwrap();
        until("Carla también la tiene", || beto.newer.lock().unwrap().len() == 2).await;
        ana.leave().await;
        until("queda la de Carla", || beto.newer().is_some_and(|offer| offer.from == carla.id())).await;
        carla.leave().await;
        until("no queda ninguna", || beto.newer().is_none()).await;
        beto.leave().await;
    }

    /// Lo que pasará cuando cambie el protocolo: no se entienden, pero se pueden actualizar.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_of_another_version_says_so() {
        for (alpns, expected) in [(&[b"dslite/puerta/99" as &[u8], update::ALPN][..], true), (&[b"dslite/puerta/2"], false)] {
            let net = Net::Local(MemoryLookup::new());
            let code = crate::code::generate();
            let door = bind(&net, Keys::derive(&code).door, alpns).await.unwrap();
            reachable(&net, &door).await.unwrap();
            let other = door.clone();
            tokio::spawn(async move {
                while let Some(incoming) = other.accept().await {
                    if let Ok(conn) = incoming.await {
                        tokio::spawn(update::serve(conn));
                    }
                }
            });
            let offer = Offer { version: update::tests::NEW, from: door.id() };
            let answer = join(&net, &code, "Ana").await.err();
            assert_eq!(answer, Some(if expected { Fail::Newer(offer) } else { Fail::Older }));
            door.close().await;
        }
    }

    /// Conocer la dirección alcanza para pedir el programa, pero no para que crean lo que uno anuncia.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stranger_cannot_announce_a_version() {
        let net = Net::Local(MemoryLookup::new());
        let ana = create(&net, &crate::code::generate(), "Ana").await;
        let ep = bind(&net, SecretKey::generate(), &[]).await.unwrap();
        for (keys, target, believed) in [
            (Keys::derive("0123456789"), ana.keys.door.public(), false),
            (ana.keys.clone(), ana.id(), true),
        ] {
            let conn = ep.connect(target, update::ALPN).await.unwrap();
            prove(&conn, &keys, ep.id()).await.unwrap();
            let serving = tokio::spawn(update::serve(conn.clone()));
            for _ in 0..20 {
                if ana.newer().is_some() {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(ana.newer().is_some(), believed);
            conn.close(LEFT, b"");
            serving.await.unwrap();
        }
        ana.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_group_with_a_new_code_leaves_the_expelled_behind() {
        let net = Net::Local(MemoryLookup::new());
        let [ana, beto, carla] = group_of_three(&net).await;
        let old = ana.code.clone();
        ana.decide(|me| me.set_expelled(card(&carla), "Carla", true));
        until("Carla afuera", || carla.ended() == Some(End::Expelled) && names(&ana) == ["Beto"]).await;
        beto.renew();
        assert!(beto.moved().is_none(), "solo quien fundó el grupo");
        // Aunque lo mande igual, a Ana no la mueve.
        beto.peers()[0].tell(Msg::Moved(crate::code::generate(), None));
        beto.say("sigue acá");
        until("Ana lo leyó", || texts(&ana).contains(&"sigue acá".into())).await;
        assert!(ana.ended().is_none() && ana.moved().is_none());

        assert!(ana.members()[0].follows);
        ana.renew();
        until("los dos pasan", || [&ana, &beto].iter().all(|r| r.ended() == Some(End::Moved))).await;
        let (hers, his) = (ana.moved().unwrap(), beto.moved().unwrap());
        assert!(hers.code == his.code && hers.code != old && his.me() == card(&beto));
        let ana = open(&net, hers, "Ana").await.unwrap();
        let beto = open(&net, his, "Beto").await.unwrap();
        until("juntos en el nuevo", || names(&ana) == ["Beto"] && names(&beto) == ["Ana"]).await;
        until("Ana lo administra", || ana.is_admin() && beto.member().unwrap().has_admin()).await;
        assert_eq!(join(&net, &old, "Otra").await.err(), Some(Fail::NotFound));
        ana.leave().await;
        beto.leave().await;
    }

    fn boards(room: &Room) -> Vec<(Option<EndpointId>, Surface, usize)> {
        let mut found = Vec::new();
        room.with_boards(|who, board| {
            found.push((who, board.surface, board.strokes().iter().map(|s| s.points.len()).sum()));
        });
        found
    }

    fn line(id: u32, points: u16) -> Piece {
        Piece { id, ink: 0, wide: 0, points: (0..points).map(|i| (i, i)).collect() }
    }

    /// La mano y la pizarra llegan, también a quien entra después; y solo valen las de un admin.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_class_raises_hands_and_sees_the_board() {
        let net = Net::Local(MemoryLookup::new());
        let profe = open(&net, Membership::found("Álgebra", Scope::Education), "Profe").await.unwrap();
        until("código listo", || profe.entry() == Entry::Open).await;
        let code = profe.code.clone();
        let (ana, beto) = (join(&net, &code, "Ana").await.unwrap(), join(&net, &code, "Beto").await.unwrap());
        until("se ven", || [&profe, &ana, &beto].iter().all(|r| names(r).len() == 2)).await;
        until("saben quién enseña", || [&ana, &beto].iter().all(|r| r.member().unwrap().has_admin())).await;

        beto.raise_hand(true);
        until("la primera mano", || profe.members()[0].hand.is_some() && names(&profe)[0] == "Beto").await;
        sleep(Duration::from_millis(1100)).await;
        ana.raise_hand(true);
        until("en el orden en que la levantaron", || profe.members().iter().all(|m| m.hand.is_some())).await;
        assert_eq!(names(&profe), ["Beto", "Ana"]);

        assert!(!profe.draw(line(1, 5)), "sin pizarra no hay dónde");
        profe.set_board(Some(Surface::Blank));
        assert!(profe.draw(line(1, 5)) && profe.draw(line(1, 5)) && profe.draw(line(2, 3)));
        until("la ven", || boards(&ana) == [(Some(profe.id()), Surface::Blank, 13)]).await;
        // Una cuarta persona entra mientras dibuja: ni le falta ni le llega repetido.
        let carla = tokio::spawn({
            let (net, code) = (net.clone(), code.clone());
            async move { join(&net, &code, "Carla").await.unwrap() }
        });
        for id in 10..110 {
            assert!(profe.draw(line(id, 7)));
            sleep(Duration::from_millis(15)).await;
        }
        let carla = carla.await.unwrap();
        profe.erase(&[2]);
        let whole = [(Some(profe.id()), Surface::Blank, 710)];
        until("todos ven lo mismo", || [&ana, &beto, &carla].iter().all(|r| boards(r) == whole)).await;
        until("y las manos", || names(&carla)[..2] == ["Beto", "Ana"]).await;

        // Un alumno no le baja la mano a otro, ni le pone una pizarra a la clase.
        ana.lower_hand(beto.id());
        ana.set_board(Some(Surface::Blank));
        ana.draw(line(1, 4));
        profe.lower_hand(ana.id());
        until("el profesor sí la baja", || ana.hand().is_none()).await;
        until("se enteran", || beto.members().iter().all(|m| m.hand.is_none())).await;
        assert!(beto.hand().is_some() && boards(&beto) == whole && boards(&ana) == whole);

        profe.set_board(Some(Surface::Screen));
        until("vacía otra vez", || boards(&beto) == [(Some(profe.id()), Surface::Screen, 0)]).await;
        profe.set_board(None);
        until("se cierra", || [&profe, &ana, &beto, &carla].iter().all(|r| boards(r).is_empty())).await;
        for room in [profe, ana, beto, carla] {
            room.leave().await;
        }
    }

    /// Con la 0.10.1 la clase sigue igual, pero no recibe lo que no conoce.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_board_does_not_cut_off_the_previous_version() {
        let net = Net::Local(MemoryLookup::new());
        let profe = open(&net, Membership::found("Álgebra", Scope::Education), "Profe").await.unwrap();
        until("código listo", || profe.entry() == Entry::Open).await;
        let old = [MOVING_MESH, GROUP_MESH, PRIVATE_MESH, OLD_MESH, update::ALPN];
        let ep = bind(&net, SecretKey::generate(), &old).await.unwrap();
        let info = Info { creator: ep.id(), ..profe.info.clone() };
        let code = profe.code.clone();
        profe.set_board(Some(Surface::Blank));
        profe.draw(line(1, 5));
        let vieja = Room::start(code.clone().into(), info, derive(&code).await, ep, "Vieja", net.clone(), silent());
        profe.dial(vieja.ep.addr()).await;
        until("se conocen", || profe.members().first().is_some_and(|m| m.card.is_some())).await;
        assert!(!profe.members()[0].board && profe.members()[0].follows);
        profe.draw(line(2, 5));
        vieja.raise_hand(true);
        sleep(INK * 3).await;
        profe.say("sigue");
        until("sigue conectada", || texts(&vieja).contains(&"sigue".into())).await;
        assert!(boards(&vieja).is_empty() && profe.members()[0].hand.is_none());
        for room in [profe, vieja] {
            room.leave().await;
        }
    }

    /// Con la 0.9.0 el grupo sigue como siempre, pero no puede pasar solo al código nuevo.
    #[tokio::test(flavor = "multi_thread")]
    async fn someone_on_the_previous_version_is_told_apart() {
        let net = Net::Local(MemoryLookup::new());
        let ana = open(&net, Membership::found("Los de siempre", Scope::Gaming), "Ana").await.unwrap();
        until("código listo", || ana.entry() == Entry::Open).await;
        let ep = bind(&net, SecretKey::generate(), &[GROUP_MESH, PRIVATE_MESH, OLD_MESH, update::ALPN]).await.unwrap();
        let info = Info { creator: ep.id(), ..ana.info.clone() };
        let code = ana.code.clone();
        let vieja = Room::start(code.clone().into(), info, derive(&code).await, ep, "Vieja", net.clone(), silent());
        ana.dial(vieja.ep.addr()).await;
        until("se conocen", || ana.members().first().is_some_and(|m| m.card.is_some())).await;
        until("sabe quién administra", || vieja.member().unwrap().has_admin()).await;
        assert!(!ana.members()[0].follows);
        ana.set_extra(Some((1280, 720)));
        until("ve la segunda transmisión", || vieja.members()[0].extra.is_some()).await;
        ana.renew();
        until("Ana pasa", || ana.ended() == Some(End::Moved)).await;
        assert!(vieja.ended().is_none());
        vieja.leave().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_people_with_the_same_name_are_told_apart() {
        let net = Net::Local(MemoryLookup::new());
        let code = crate::code::generate();
        let ana = create(&net, &code, "Ana").await;
        let beto = join(&net, &code, "Beto").await.unwrap();
        let other = join(&net, &code, " a\u{200B}NA ").await.unwrap();
        until("todos", || [&ana, &beto, &other].iter().all(|r| r.members().len() == 2)).await;
        let of = |room: &Room, id| room.members().into_iter().find(|m| m.id == id).unwrap().name;
        assert!(of(&beto, ana.id()).starts_with("Ana #") && of(&beto, other.id()).starts_with("aNA #"));
        assert!(of(&ana, other.id()).starts_with("aNA #") && of(&ana, beto.id()) == "Beto");
        other.say("hola");
        until("también en el chat", || {
            beto.with_chat(|c| c.iter().any(|l| l.author.as_ref().is_some_and(|name| name.starts_with("aNA #"))))
        })
        .await;
        other.leave().await;
        until("ya no hace falta", || of(&beto, ana.id()) == "Ana").await;
        ana.leave().await;
        beto.leave().await;
    }

    #[test]
    fn outside_text_is_cleaned() {
        assert_eq!(clean("a\u{202E}b\u{200B}c 👨\u{200D}👩", 10), "abc 👨\u{200D}👩");
        assert_eq!(clean("  a\u{0}b\n\tc  ", 10), "ab\nc");
        assert_eq!(clean(&"ñ".repeat(50), MAX_NAME).chars().count(), MAX_NAME);
    }
}
