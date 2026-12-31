//! Instalación para el usuario actual, sin permisos de administrador: copia el programa, crea los
//! accesos directos y se anota en "Aplicaciones instaladas" para poder desinstalarlo.

use std::{
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use windows::{
    Win32::{
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile},
            Registry::{HKEY_CURRENT_USER, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegDeleteTreeW, RegSetKeyValueW},
            Threading::CREATE_NO_WINDOW,
        },
        UI::{
            Shell::{
                FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT,
                SHGetKnownFolderPath, ShellLink,
            },
            WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO},
        },
    },
    core::{GUID, HSTRING, Interface},
};

use crate::guard;

// Hasta la 0.9.0 la app se llamaba DSLite. La carpeta, el archivo y el registro siguen igual, para que
// las copias ya instaladas se actualicen en su lugar.
const OLD_LINK: &str = "DSLite.lnk";
const EXE: &str = "DSLite.exe";
const OLD: &str = "DSLite-vieja-";
const NEW: &str = "DSLite-nueva-";
pub const UNINSTALL: &str = "--desinstalar";

/// Dónde va cada cosa.
struct Places {
    folder: PathBuf,
    shortcuts: Vec<PathBuf>,
    registry: String,
}

impl Places {
    fn usual() -> Result<Self> {
        let link = |folder: &GUID| known_folder(folder).map(|path| path.join("Parlanda.lnk"));
        Ok(Self {
            folder: known_folder(&FOLDERID_LocalAppData)?.join("Programs").join("DSLite"),
            shortcuts: vec![link(&FOLDERID_Programs)?, link(&FOLDERID_Desktop)?],
            registry: r"Software\Microsoft\Windows\CurrentVersion\Uninstall\DSLite".into(),
        })
    }

    fn exe(&self) -> PathBuf {
        self.folder.join(EXE)
    }
}

fn known_folder(id: &GUID) -> Result<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(text?))
    }
}

/// Qué ofrecer: instalar, cambiar la instalada por esta, o nada si ya es la misma.
pub fn offer() -> Option<&'static str> {
    let (current, installed) = (std::env::current_exe().ok()?, Places::usual().ok()?.exe());
    if !installed.exists() {
        return Some("Instalar en este equipo");
    }
    let same = |a: &Path, b: &Path| {
        let size = |path: &Path| fs::metadata(path).map(|file| file.len()).ok();
        size(a) == size(b) && fs::read(a).ok() == fs::read(b).ok()
    };
    (!same(&current, &installed)).then_some("Instalar esta versión")
}

/// Instala esta copia y la abre.
pub fn install() -> Result<()> {
    let places = Places::usual()?;
    put(&places)?;
    Command::new(places.exe()).arg(guard::ANOTHER).spawn().context("abrir la copia instalada")?;
    Ok(())
}

fn put(places: &Places) -> Result<()> {
    let exe = places.exe();
    fs::create_dir_all(&places.folder).context("crear la carpeta")?;
    clean(&places.folder);
    swap(&exe, &fs::read(std::env::current_exe()?).context("leer el programa")?)?;
    rename_links(places);
    for path in &places.shortcuts {
        shortcut(&exe, path).with_context(|| format!("crear {}", path.display()))?;
    }
    register(places, &exe)
}

/// Cambia el programa en uso por la versión nueva. Se ve al volver a abrirlo.
pub fn replace(new: &[u8]) -> Result<()> {
    swap(&std::env::current_exe()?, new)
}

/// Un programa abierto no se puede borrar ni pisar, pero sí cambiar de nombre.
fn swap(exe: &Path, new: &[u8]) -> Result<()> {
    let id = std::process::id();
    let (fresh, old) = (exe.with_file_name(format!("{NEW}{id}.exe")), exe.with_file_name(format!("{OLD}{id}.exe")));
    // Primero el archivo completo: si falla, la versión anterior queda como estaba.
    let written = fs::write(&fresh, new).context("escribir la versión nueva");
    let moved = written.and_then(|()| {
        if exe.exists() {
            fs::rename(exe, &old).context("apartar la versión anterior")?;
        }
        fs::rename(&fresh, exe).context("poner la versión nueva").inspect_err(|_| {
            let _ = fs::rename(&old, exe);
        })
    });
    moved.inspect_err(|_| {
        let _ = fs::remove_file(&fresh);
    })
}

/// Al abrir: borra lo que dejó la actualización anterior y corrige la versión que muestra Windows.
pub fn settle(exe: &Path, updated: bool) {
    if let Some(folder) = exe.parent() {
        clean(folder);
    }
    if updated && let Ok(places) = Places::usual() && places.exe() == exe {
        rename_links(&places);
        let _ = register(&places, exe);
    }
}

/// Los accesos directos de antes pasan a tener el nombre nuevo.
fn rename_links(places: &Places) {
    for path in &places.shortcuts {
        let _ = fs::rename(path.with_file_name(OLD_LINK), path);
    }
}

fn clean(folder: &Path) {
    for file in fs::read_dir(folder).into_iter().flatten().flatten().filter(|f| is_leftover(&f.path())) {
        let _ = fs::remove_file(file.path());
    }
}

/// El programa puede estar en Descargas o en el escritorio: solo cuentan los nombres propios.
fn is_leftover(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let id = name.strip_prefix(OLD).or(name.strip_prefix(NEW)).and_then(|rest| rest.strip_suffix(".exe"));
    id.is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn shortcut(exe: &Path, path: &Path) -> Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe))?;
        link.SetDescription(&HSTRING::from("Voz, chat y pantalla con tus amigos"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(path), true)?;
    }
    Ok(())
}

fn register(places: &Places, exe: &Path) -> Result<()> {
    let key = HSTRING::from(&places.registry);
    let set = |name: &str, kind: REG_VALUE_TYPE, data: &[u8]| unsafe {
        let (data, length) = (Some(data.as_ptr().cast()), data.len() as u32);
        RegSetKeyValueW(HKEY_CURRENT_USER, &key, &HSTRING::from(name), kind.0, data, length).ok()
    };
    let text = |name: &str, value: &str| {
        let wide: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        set(name, REG_SZ, &wide)
    };
    let number = |name: &str, value: u32| set(name, REG_DWORD, &value.to_le_bytes());
    text("DisplayName", "Parlanda")?;
    text("DisplayVersion", env!("CARGO_PKG_VERSION"))?;
    text("DisplayIcon", &exe.display().to_string())?;
    text("InstallLocation", &places.folder.display().to_string())?;
    text("UninstallString", &format!("\"{}\" {UNINSTALL}", exe.display()))?;
    number("EstimatedSize", (fs::metadata(exe)?.len() / 1024) as u32)?;
    number("NoModify", 1)?;
    number("NoRepair", 1)?;
    Ok(())
}

pub fn uninstall() -> Result<()> {
    if guard::is_running() {
        guard::message("Cierra Parlanda antes de desinstalarla.", MB_OK | MB_ICONWARNING);
        return Ok(());
    }
    let question = "¿Desinstalar Parlanda?\n\nTus grupos guardados se conservan en %APPDATA%\\DSLite, \
                    por si la vuelves a instalar.";
    if guard::message(question, MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Ok(());
    }
    remove(&Places::usual()?)
}

fn remove(places: &Places) -> Result<()> {
    rename_links(places);
    for path in &places.shortcuts {
        let _ = fs::remove_file(path);
    }
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&places.registry)) };
    // Este programa no puede borrarse a sí mismo mientras corre: lo hace otro en un momento. Solo
    // borra sus propios archivos; si alguien guardó algo más en la carpeta, queda.
    let folder = places.folder.display();
    let script = format!(
        "/c ping -n 3 127.0.0.1 >nul & del /f /q \"{folder}\\{EXE}\" \"{folder}\\{NEW}*.exe\" \"{folder}\\{OLD}*.exe\" & rmdir \"{folder}\""
    );
    Command::new("cmd")
        .raw_arg(script)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .context("borrar los archivos")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread::sleep, time::Duration};
    use windows::Win32::System::{
        Com::{COINIT_MULTITHREADED, CoInitializeEx, STGM_READ},
        Registry::{RRF_RT_REG_SZ, RegGetValueW},
    };

    #[test]
    fn usual_places_exist() {
        let places = Places::usual().unwrap();
        assert!(places.exe().ends_with(r"AppData\Local\Programs\DSLite\DSLite.exe"), "{:?}", places.exe());
        assert!(places.shortcuts.iter().all(|p| p.parent().unwrap().is_dir()), "{:?}", places.shortcuts);
    }

    #[test]
    fn only_its_own_leftovers_are_deleted() {
        assert!(is_leftover(Path::new(r"C:\x\DSLite-vieja-123.exe")) && is_leftover(Path::new("DSLite-nueva-9.exe")));
        for other in ["DSLite.exe", "DSLite-vieja-.exe", "DSLite-vieja-foto.exe", "vieja-123.exe", "DSLite-vieja-1.txt"] {
            assert!(!is_leftover(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn a_failed_swap_keeps_the_program() {
        let folder = std::env::temp_dir().join(format!("dslite cambio {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let exe = folder.join("mi app.exe");
        fs::write(&exe, "uno").unwrap();
        swap(&exe, b"dos").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"dos");
        clean(&folder);
        // Con el archivo tomado por otro, no se puede apartar: queda el que estaba y nada más.
        use std::os::windows::fs::OpenOptionsExt;
        let taken = fs::OpenOptions::new().read(true).share_mode(1).open(&exe).unwrap();
        assert!(swap(&exe, b"tres").is_err());
        drop(taken);
        assert_eq!(fs::read(&exe).unwrap(), b"dos");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn installs_updates_and_leaves_nothing_behind() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let base = std::env::temp_dir().join(format!("dslite prueba {}", std::process::id()));
        let places = Places {
            folder: base.join("Programs").join("DSLite"),
            shortcuts: vec![base.join("uno").join("Parlanda.lnk"), base.join("dos").join("Parlanda.lnk")],
            registry: format!(r"Software\DSLite-prueba-{}", std::process::id()),
        };
        for path in &places.shortcuts {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path.with_file_name(OLD_LINK), "de la 0.9.0").unwrap();
        }
        put(&places).unwrap();
        assert!(places.shortcuts.iter().all(|p| p.exists() && !p.with_file_name(OLD_LINK).exists()));
        put(&places).unwrap(); // Encima de una instalada: queda una sola, y la anterior aparte.
        assert_eq!(fs::metadata(places.exe()).unwrap().len(), fs::metadata(std::env::current_exe().unwrap()).unwrap().len());
        assert_eq!(fs::read_dir(&places.folder).unwrap().flatten().filter(|f| is_leftover(&f.path())).count(), 1);

        for path in &places.shortcuts {
            let mut target = [0u16; 512];
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(path.as_path()), STGM_READ).unwrap();
                link.GetPath(&mut target, std::ptr::null_mut(), 0).unwrap();
            }
            let target = String::from_utf16_lossy(&target);
            assert_eq!(fs::canonicalize(target.trim_end_matches('\0')).unwrap(), fs::canonicalize(places.exe()).unwrap());
        }
        let read = || {
            let (mut text, mut size) = ([0u16; 512], 1024);
            let (key, name) = (HSTRING::from(&places.registry), HSTRING::from("UninstallString"));
            let into = Some(text.as_mut_ptr().cast());
            let result = unsafe {
                RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, into, Some(&mut size))
            };
            result.is_ok().then(|| String::from_utf16_lossy(&text[..size as usize / 2 - 1]))
        };
        assert_eq!(read().unwrap(), format!("\"{}\" {UNINSTALL}", places.exe().display()));

        remove(&places).unwrap();
        assert!(places.shortcuts.iter().all(|p| !p.exists()) && read().is_none());
        for _ in 0..50 {
            if !places.folder.exists() {
                break;
            }
            sleep(Duration::from_millis(200));
        }
        assert!(!places.folder.exists(), "quedaron archivos");
        fs::remove_dir_all(base).unwrap();
    }
}
