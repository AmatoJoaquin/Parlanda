//! Lo que queda guardado en el equipo: el nombre, los códigos de los grupos y los ajustes. La foto
//! de perfil va aparte, en `photo.rs`.

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::LazyLock,
    thread::sleep,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{group::Membership, keys::Keys, net::Saved};

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    pub groups: Vec<Group>,
    /// Identificadores de Windows, o `None` para usar el predeterminado.
    pub mic: Option<String>,
    pub speaker: Option<String>,
    /// Porcentaje al que se oye a cada persona, por nombre: su identidad cambia en cada sala.
    pub volumes: BTreeMap<String, f32>,
    /// Si al mirar una pantalla no se quiere el chat al lado, para verla más grande.
    pub hide_chat: bool,
    /// Si al compartir pantalla no se quiere ver la propia transmisión.
    pub hide_preview: bool,
    pub keys: Keys,
    /// Volumen, en dB, desde el que se abre el micrófono. `None` si está siempre abierto.
    pub threshold: Option<i32>,
    pub no_chimes: bool,
    /// Lo guardado existe pero no se pudo leer: no se guarda nada, para no borrar los grupos.
    #[serde(skip)]
    pub unread: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub code: String,
}

/// Carpeta de la app en el perfil del usuario.
pub fn folder() -> Option<PathBuf> {
    // Las pruebas tocan los botones de verdad, y una borró los grupos de quien las corría.
    if cfg!(test) {
        return Some(std::env::temp_dir().join(format!("parlanda datos {}", std::process::id())));
    }
    static FOLDER: LazyLock<Option<PathBuf>> =
        LazyLock::new(|| Some(adopt(Path::new(&std::env::var_os("APPDATA")?), Duration::from_secs(2))));
    FOLDER.clone()
}

/// Hasta la 0.10 la carpeta se llamaba DSLite: pasa entera al nombre nuevo. Si otro programa la tiene
/// tomada se usa donde está, y se intenta la próxima vez.
fn adopt(base: &Path, patience: Duration) -> PathBuf {
    let (new, old) = (base.join("Parlanda"), base.join("DSLite"));
    let started = Instant::now();
    while !new.exists() && old.exists() && fs::rename(&old, &new).is_err() {
        if started.elapsed() > patience {
            return old;
        }
        sleep(Duration::from_millis(50));
    }
    new
}

fn path() -> Option<PathBuf> {
    Some(folder()?.join("config.json"))
}

fn room_path() -> Option<PathBuf> {
    Some(folder()?.join("sala.json"))
}

/// Aparte de los ajustes: una versión anterior, al guardarlos, descarta lo que no conoce, y con la
/// clave de un grupo se perdería la administración para siempre.
fn groups_path() -> Option<PathBuf> {
    Some(folder()?.join("grupos.json"))
}

/// Lo que hay en `path`, o `None` si no se pudo leer: entonces tampoco hay que pisarlo.
fn read<T: Default + DeserializeOwned>(path: &Path) -> Option<T> {
    let started = Instant::now();
    let text = loop {
        match fs::read(path) {
            Ok(text) => break text,
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(T::default()),
            // Otro programa lo tiene tomado, como un antivirus: suele soltarlo enseguida.
            Err(_) if started.elapsed() < Duration::from_secs(2) => sleep(Duration::from_millis(50)),
            Err(e) => {
                eprintln!("[config] no se pudo leer: {e}");
                return None;
            }
        }
    };
    Some(serde_json::from_slice(&text).unwrap_or_else(|e| {
        // Los códigos y las claves de los grupos no se recuperan de otro lado: se aparta, no se pisa.
        eprintln!("[config] ilegible, se guarda una copia: {e}");
        let _ = fs::rename(path, path.with_extension("dañado.json"));
        T::default()
    }))
}

fn write(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec_pretty(value)?)?;
    fs::rename(temp, path)
}

/// Quién es este usuario en cada grupo y qué sabe de él.
#[derive(Default)]
pub struct Memberships {
    known: Vec<Membership>,
    unread: bool,
}

impl Memberships {
    pub fn load() -> Self {
        let known = groups_path().and_then(|path| read(&path));
        Self { unread: known.is_none(), known: known.unwrap_or_default() }
    }

    /// Con qué identidad se entra a la sala `here` del grupo: una nueva si no se tenía.
    pub fn get(&self, code: &str, here: u32) -> Membership {
        let known = self.known.iter().find(|member| member.code == code).cloned();
        let mut member = known.unwrap_or_else(|| code.to_owned().into());
        member.here = here;
        member
    }

    pub fn known(&self, code: &str) -> Option<&Membership> {
        self.known.iter().find(|member| member.code == code)
    }

    /// También se conservan los de los grupos que se quitan de la lista: al volver con el código se
    /// sigue siendo la misma persona, y el admin sigue siendo admin.
    pub fn keep(&mut self, mut member: Membership) {
        if let Some(old) = self.known.iter().position(|old| old.code == member.code) {
            member.learn(self.known.remove(old).book()); // Lo que se supo por otro lado no se pierde.
        }
        self.known.push(member);
        if self.unread {
            return;
        }
        if let Err(e) = groups_path().ok_or(ErrorKind::NotFound.into()).and_then(|path| write(&path, &self.known)) {
            eprintln!("[config] no se pudieron guardar los grupos: {e}");
        }
    }
}

/// Anota la sala en la que se está, para volver si la app se cae. `None` al salir de ella.
pub fn save_room(room: Option<&Saved>) {
    let Some(path) = room_path() else { return };
    match room.and_then(|room| serde_json::to_vec(room).ok()) {
        Some(text) => {
            let temp = path.with_extension("tmp");
            let _ = fs::write(&temp, text).and_then(|()| fs::rename(temp, path));
        }
        None => {
            let _ = fs::remove_file(path);
        }
    }
}

/// La sala en la que se estaba al caerse la app.
pub fn take_room() -> Option<Saved> {
    let path = room_path()?;
    let text = fs::read(&path).ok()?;
    let _ = fs::remove_file(path);
    serde_json::from_slice(&text).ok()
}

impl Config {
    pub fn load() -> Self {
        path().map_or_else(Self::default, |path| Self::read(&path))
    }

    fn read(path: &Path) -> Self {
        read(path).unwrap_or_else(|| Self { unread: true, ..Self::default() })
    }

    pub fn save(&self) {
        if self.unread {
            return;
        }
        if let Err(e) = path().ok_or(ErrorKind::NotFound.into()).and_then(|path| write(&path, self)) {
            eprintln!("[config] no se pudo guardar: {e}");
        }
    }

    /// Agrega el grupo, o le cambia el nombre si un admin le puso otro.
    pub fn remember(&mut self, name: &str, code: &str) {
        match self.groups.iter_mut().find(|g| g.code == code) {
            Some(group) if group.name == name || name.is_empty() => return,
            Some(group) => group.name = name.into(),
            None => self.groups.push(Group { name: name.into(), code: code.into() }),
        }
        self.save();
    }

    /// Quien fundó el grupo le cambió el código: el anterior ya no sirve.
    pub fn replace(&mut self, name: &str, old: &str, new: &str) {
        match self.groups.iter_mut().find(|g| g.code == old) {
            Some(group) => *group = Group { name: name.into(), code: new.into() },
            None => self.groups.push(Group { name: name.into(), code: new.into() }),
        }
        self.save();
    }

    /// Un admin le cambió el nombre. Si no está en la lista, no lo agrega.
    pub fn rename(&mut self, name: &str, code: &str) {
        if self.groups.iter().any(|g| g.code == code) {
            self.remember(name, code);
        }
    }

    pub fn forget(&mut self, code: &str) {
        self.groups.retain(|g| g.code != code);
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::{MAIN, Scope};
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn what_was_saved_under_the_old_name_comes_along() {
        let base = std::env::temp_dir().join(format!("parlanda mudanza {}", std::process::id()));
        let (old, new) = (base.join("DSLite"), base.join("Parlanda"));
        assert_eq!(adopt(&base, Duration::ZERO), new, "la primera vez no hay nada que traer");
        fs::create_dir_all(&old).unwrap();
        for file in ["config.json", "grupos.json", "sala.json", "foto.jpg"] {
            fs::write(old.join(file), file).unwrap();
        }
        // Con un archivo tomado por otro programa se sigue donde estaba, sin perder nada.
        use std::os::windows::fs::OpenOptionsExt;
        let taken = fs::OpenOptions::new().read(true).share_mode(1).open(old.join("config.json")).unwrap();
        assert_eq!(adopt(&base, Duration::ZERO), old);
        assert!(!new.exists() && fs::read_dir(&old).unwrap().count() == 4);
        drop(taken);
        assert_eq!(adopt(&base, Duration::from_secs(5)), new);
        assert!(!old.exists() && fs::read_dir(&new).unwrap().count() == 4);
        // Si después se usa una versión vieja, lo suyo no pisa lo nuevo.
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("grupos.json"), "otro").unwrap();
        assert_eq!(adopt(&base, Duration::ZERO), new);
        assert_eq!(fs::read(new.join("grupos.json")).unwrap(), b"grupos.json");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn tests_never_touch_the_real_settings() {
        let real = PathBuf::from(std::env::var_os("APPDATA").unwrap());
        assert!([folder(), path(), room_path(), groups_path()].iter().flatten().all(|path| !path.starts_with(&real)));
    }

    /// Perder la clave es perder la administración del grupo para siempre.
    #[test]
    fn the_same_person_comes_back_to_a_group() {
        let mut groups = Memberships::load();
        let mut me = Membership::found("Los de siempre", Scope::Gaming);
        let old = me.clone();
        me.create_subgroup("PoE 2");
        groups.keep(me.clone());
        groups.keep(old); // Una copia de antes no borra lo que ya se sabía.
        let groups = Memberships::load();
        let back = groups.get(&me.code, 7);
        assert!(back.i_am_admin() && back.me() == me.me() && back.here == 7);
        assert_eq!(back.subgroups().len(), 1);
        assert!(!groups.get("ABCDEFGHJK", MAIN).has_admin(), "de uno que no se conoce, nada");
    }

    #[test]
    fn saved_groups_survive_a_file_that_cannot_be_read() {
        let folder = std::env::temp_dir().join(format!("parlanda config {}", std::process::id()));
        let path = folder.join("config.json");
        let new = Config::read(&path);
        assert!(new.groups.is_empty() && !new.unread, "la primera vez no hay nada que leer");
        let group = Group { name: "Los de siempre".into(), code: "ABCDEFGHJK".into() };
        write(&path, &Config { groups: vec![group], ..new }).unwrap();
        let groups = || Config::read(&path).groups.len();
        assert_eq!(groups(), 1);

        let take = || fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let other = take();
        let release = std::thread::spawn(move || {
            sleep(Duration::from_millis(300));
            drop(other);
        });
        assert_eq!(groups(), 1, "no esperó a que lo soltaran");
        release.join().unwrap();

        let other = take();
        assert!(Config::read(&path).unread, "arranca vacía sin saber que había algo");
        drop(other);
        assert_eq!(groups(), 1);

        fs::write(&path, "{ roto").unwrap();
        assert_eq!(groups(), 0);
        assert!(path.with_extension("dañado.json").exists(), "lo ilegible se aparta, no se pisa");
        fs::remove_dir_all(folder).unwrap();
    }
}
