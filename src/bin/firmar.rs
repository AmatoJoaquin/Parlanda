//! Prepara una versión para repartir: `publicar.ps1` lo llama después de compilar.
//!
//! La primera vez crea la clave. `firma.key` es secreta: quien la tenga puede publicar
//! actualizaciones, y sin ella no se puede publicar ninguna.

#[path = "../firma.rs"]
mod firma;

use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};
use iroh::{PublicKey, SecretKey};

const SECRET: &str = "firma.key";
const PUBLIC: &str = "assets/firma.pub";
const BUILT: &str = "target/release/parlanda.exe";
const READY: &str = "publicar/Parlanda.exe";

fn main() -> Result<()> {
    if !Path::new(SECRET).exists() {
        ensure!(
            !Path::new(PUBLIC).exists(),
            "falta {SECRET}. Recupéralo de tu copia: con otra clave, las versiones ya repartidas \
             no aceptarían la actualización"
        );
        let key = SecretKey::generate();
        let text: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        fs::write(SECRET, text)?;
        fs::write(PUBLIC, key.public().to_string())?;
        println!("Clave creada en {SECRET}. Guarda una copia fuera de este equipo y no la compartas.");
        println!("Ahora compila la app, que lleva dentro la parte pública.");
        return Ok(());
    }
    let key: SecretKey = fs::read_to_string(SECRET)?.trim().parse().context("leer la clave")?;
    let public: PublicKey = fs::read_to_string(PUBLIC)?.trim().parse()?;
    ensure!(key.public() == public, "{SECRET} no corresponde a {PUBLIC}");

    let version = firma::current();
    if let Ok(last) = fs::read(READY).map_err(anyhow::Error::from).and_then(|file| firma::open(&file, &public))
        && last >= version
    {
        println!("Aviso: ya habías publicado la {}. Sube `version` en Cargo.toml o nadie recibirá esta.", dots(last));
    }
    let exe = fs::read(BUILT).with_context(|| format!("leer {BUILT}"))?;
    ensure!(firma::open(&exe, &public).is_err(), "{BUILT} ya estaba firmado");
    let ready = firma::seal(exe, version, &key);
    ensure!(firma::open(&ready, &public)? == version, "la firma no se pudo comprobar");
    fs::create_dir_all("publicar")?;
    // Puede estar abierto, y Windows no deja pisarlo, pero sí cambiarle el nombre. Si no se puede
    // borrar todavía, lo borra la app al volver a abrirse.
    let old = format!("publicar/Parlanda-vieja-{}.exe", std::process::id());
    let open = fs::rename(READY, &old).is_ok();
    if let Err(e) = fs::write(READY, ready) {
        if open {
            fs::rename(&old, READY)?;
        }
        return Err(e).context("escribir la versión nueva");
    }
    let _ = fs::remove_file(&old);
    println!("Lista la versión {} en {READY}", dots(version));
    Ok(())
}

fn dots((a, b, c): firma::Version) -> String {
    format!("{a}.{b}.{c}")
}
