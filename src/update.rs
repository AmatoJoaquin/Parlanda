//! Actualizaciones entre amigos. Al encontrarse, dos equipos comparan versiones, y el que tiene
//! la más vieja puede pedirle el programa al otro. No importa de quién venga: solo se acepta si
//! lo firmó quien publica.

use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use iroh::{
    EndpointId, PublicKey,
    endpoint::{Connection, RecvStream},
};
use tokio::time::timeout;

pub use crate::firma::Version;
use crate::{firma, pace::Pace};

/// Este protocolo no debe cambiar nunca: es lo que permite actualizarse aunque lo demás cambie.
pub const ALPN: &[u8] = b"dslite/actualizar/1";

const WHICH: u8 = 0;
const FILE: u8 = 1;
const NONE: Version = (0, 0, 0);
const MAX_FILE: u64 = 200 << 20;
/// Lo que se le contesta a cualquiera: las versiones anteriores piden el programa sin decir quiénes son,
/// así que no se puede exigir el código. Alcanza para que se actualice una sala llena dos veces seguidas.
// shortcut: el tope es para todos juntos; quien lo gaste a propósito demora la actualización de los demás
static ASKED: LazyLock<Mutex<Pace>> = LazyLock::new(|| Mutex::new(Pace::new(60, 0.5)));
static GIVEN: LazyLock<Mutex<Pace>> = LazyLock::new(|| Mutex::new(Pace::new(20, 1.0 / 60.0)));
const PATIENCE: Duration = Duration::from_secs(20);
/// El programa se entrega a 4 Mbps entre todos los que lo piden, para no quitarle la subida a la llamada.
const PIECE: usize = 16 << 10;
static SPEED: LazyLock<tokio::sync::Mutex<Pace>> =
    LazyLock::new(|| tokio::sync::Mutex::new(Pace::new(16, 4e6 / 8.0 / PIECE as f32)));

#[cfg(not(test))]
static KEY: LazyLock<PublicKey> =
    LazyLock::new(|| include_str!("../assets/firma.pub").trim().parse().expect("clave pública válida"));

/// Una versión más nueva, y quién la tiene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    pub from: EndpointId,
}

pub fn dots((a, b, c): Version) -> String {
    format!("{a}.{b}.{c}")
}

/// Este programa, si está firmado y se puede repartir. Uno recién compilado no lo está.
#[cfg(not(test))]
fn mine() -> Result<(Version, Vec<u8>)> {
    let file = std::fs::read(std::env::current_exe()?)?;
    Ok((firma::open(&file, &KEY)?, file))
}

/// La versión que este equipo puede dar, para mandársela a otro.
pub async fn packed_version() -> [u8; 6] {
    // Leer y comprobar 18 MB tarda unas décimas: no debe frenar la red.
    let mine = tokio::task::spawn_blocking(|| mine().map_or(NONE, |(version, _)| version)).await;
    firma::pack(mine.unwrap_or(NONE))
}

/// La versión que manda la otra punta, solo si es más nueva que esta.
pub async fn read_version(recv: &mut RecvStream) -> Result<Option<Version>> {
    let mut version = [0; 6];
    timeout(PATIENCE, recv.read_exact(&mut version)).await??;
    let version = firma::unpack(&version).context("respuesta incompleta")?;
    Ok(Some(version).filter(|v| *v > firma::current()))
}

/// Contesta a la otra punta hasta que se cierre la conexión.
pub async fn serve(conn: Connection) {
    let within = |what| if what == WHICH { &ASKED } else { &GIVEN }.lock().unwrap().take();
    serve_with(conn, || mine().ok(), within).await
}

async fn serve_with(
    conn: Connection,
    mine: impl Fn() -> Option<(Version, Vec<u8>)> + Copy + Send + 'static,
    within: impl Fn(u8) -> bool,
) {
    while let Ok((mut send, mut recv)) = conn.accept_bi().await {
        let mut what = [0];
        let Ok(()) = recv.read_exact(&mut what).await else { continue };
        let allowed = within(what[0]);
        let mine = tokio::task::spawn_blocking(move || if allowed { mine() } else { None });
        let Ok(mine) = mine.await else { continue };
        let (version, file) = mine.unwrap_or((NONE, Vec::new()));
        let answer = async {
            if what[0] == WHICH {
                send.write_all(&firma::pack(version)).await?;
            } else {
                send.write_all(&(file.len() as u64).to_le_bytes()).await?;
                for piece in file.chunks(PIECE) {
                    SPEED.lock().await.wait().await;
                    send.write_all(piece).await?;
                }
            }
            anyhow::Ok(send.finish()?)
        };
        let _ = answer.await;
    }
}

/// La versión de la otra punta, solo si es más nueva que esta.
pub async fn ask(conn: &Connection) -> Result<Option<Version>> {
    let (mut send, mut recv) = timeout(PATIENCE, conn.open_bi()).await??;
    send.write_all(&[WHICH]).await?;
    read_version(&mut recv).await
}

/// Recibe el programa y comprueba que sea de fiar. `percent` avanza de 0 a 100.
pub async fn fetch(conn: &Connection, percent: &AtomicU32, moved: impl Fn()) -> Result<Vec<u8>> {
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&[FILE]).await?;
    let mut size = [0; 8];
    timeout(PATIENCE, recv.read_exact(&mut size)).await.context("no contesta")??;
    let size = u64::from_le_bytes(size);
    ensure!((1..=MAX_FILE).contains(&size), "ya no tiene la versión nueva");
    let mut file = Vec::with_capacity(size as usize);
    while (file.len() as u64) < size {
        let rest = size as usize - file.len();
        let chunk = timeout(PATIENCE, recv.read_chunk(rest)).await.context("se cortó la descarga")??;
        file.extend_from_slice(&chunk.context("llegó incompleta")?);
        let now = (file.len() as u64 * 100 / size) as u32;
        if percent.swap(now, Relaxed) != now {
            moved();
        }
    }
    let (version, file) =
        tokio::task::spawn_blocking(move || anyhow::Ok((firma::open(&file, &KEY)?, file))).await??;
    ensure!(version > firma::current(), "no es más nueva que esta");
    Ok(file)
}

#[cfg(test)]
static KEY: LazyLock<PublicKey> = LazyLock::new(|| tests::KEY.public());

/// En las pruebas todos tienen una versión más nueva para dar.
#[cfg(test)]
fn mine() -> Result<(Version, Vec<u8>)> {
    Ok((tests::NEW, tests::program(tests::NEW)))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use iroh::{Endpoint, SecretKey, endpoint::presets};

    pub static KEY: LazyLock<SecretKey> = LazyLock::new(|| SecretKey::from_bytes(&[7; 32]));
    pub const NEW: Version = (99, 1, 2);

    pub fn program(version: Version) -> Vec<u8> {
        firma::seal(vec![42; 300 << 10], version, &KEY)
    }

    /// Pide el programa a quien contesta con `theirs`.
    async fn get(theirs: fn() -> Option<(Version, Vec<u8>)>) -> (Result<Option<Version>>, Result<Vec<u8>>) {
        let bind = || Endpoint::builder(presets::Minimal).alpns(vec![ALPN.to_vec()]).bind();
        let (a, b) = (bind().await.unwrap(), bind().await.unwrap());
        let server = b.clone();
        tokio::spawn(async move { serve_with(server.accept().await.unwrap().await.unwrap(), theirs, |_| true).await });
        let conn = a.connect(b.addr(), ALPN).await.unwrap();
        let percent = AtomicU32::new(0);
        let result = (ask(&conn).await, fetch(&conn, &percent, || ()).await);
        if result.1.is_ok() {
            assert_eq!(percent.load(Relaxed), 100);
        }
        a.close().await;
        b.close().await;
        result
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_newer_signed_programs_are_accepted() {
        let (version, file) = get(|| mine().ok()).await;
        assert_eq!((version.unwrap(), file.unwrap()), (Some(NEW), program(NEW)));

        let (version, file) = get(|| None).await;
        assert!(version.unwrap().is_none() && file.is_err(), "no está firmado: no se ofrece");

        let (version, file) = get(|| Some((firma::current(), program(firma::current())))).await;
        assert!(version.unwrap().is_none() && file.is_err(), "es la misma versión");

        // Miente sobre la versión: la que vale es la firmada.
        assert!(get(|| Some((NEW, program((0, 0, 1))))).await.1.is_err());
        let forged = || Some((NEW, firma::seal(vec![42; 1000], NEW, &SecretKey::from_bytes(&[8; 32]))));
        assert!(format!("{:#}", get(forged).await.1.unwrap_err()).contains("firma"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nobody_can_ask_for_the_program_forever() {
        let bind = || Endpoint::builder(presets::Minimal).alpns(vec![ALPN.to_vec()]).bind();
        let (a, b) = (bind().await.unwrap(), bind().await.unwrap());
        let server = b.clone();
        tokio::spawn(async move {
            let pace = Mutex::new(Pace::new(2, 0.001));
            let conn = server.accept().await.unwrap().await.unwrap();
            serve_with(conn, || mine().ok(), |_| pace.lock().unwrap().take()).await
        });
        let conn = a.connect(b.addr(), ALPN).await.unwrap();
        let mut got = Vec::new();
        for _ in 0..4 {
            got.push(fetch(&conn, &AtomicU32::new(0), || ()).await.is_ok());
        }
        assert_eq!(got, [true, true, false, false]);
    }
}
