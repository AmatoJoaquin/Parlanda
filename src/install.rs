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
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile,
            },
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

const EXE: &str = "Parlanda.exe";
const OLD: &str = "Parlanda-vieja-";
const NEW: &str = "Parlanda-nueva-";
/// Cómo se llamaba la app hasta la 0.9.0, y sus copias instaladas hasta la 0.10. Está solo para mudarlas.
const BEFORE: &str = "DSLite";
pub const UNINSTALL: &str = "--desinstalar";

/// Dónde va cada cosa.
struct Places {
    folder: PathBuf,
    shortcuts: Vec<PathBuf>,
    registry: String,
    /// Lo mismo, con el nombre viejo.
    old_folder: PathBuf,
    old_registry: String,
}

impl Places {
    fn usual() -> Result<Self> {
        let link = |folder: &GUID| known_folder(folder).map(|path| path.join("Parlanda.lnk"));
        let programs = known_folder(&FOLDERID_LocalAppData)?.join("Programs");
        let registry = |name| format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{name}");
        Ok(Self {
            folder: programs.join("Parlanda"),
            shortcuts: vec![link(&FOLDERID_Programs)?, link(&FOLDERID_Desktop)?],
            registry: registry("Parlanda"),
            old_folder: programs.join(BEFORE),
            old_registry: registry(BEFORE),
        })
    }

    fn exe(&self) -> PathBuf {
        self.folder.join(EXE)
    }

    fn old_exe(&self) -> PathBuf {
        self.old_folder.join(format!("{BEFORE}.exe"))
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
    put(&places, true)?;
    Command::new(places.exe()).arg(guard::ANOTHER).spawn().context("abrir la copia instalada")?;
    Ok(())
}

/// Copia el programa que está corriendo y lo anota. Los accesos directos, todos o los que ya había.
fn put(places: &Places, every_link: bool) -> Result<()> {
    let exe = places.exe();
    fs::create_dir_all(&places.folder).context("crear la carpeta")?;
    clean(&places.folder);
    swap(&exe, &fs::read(std::env::current_exe()?).context("leer el programa")?)?;
    for path in &places.shortcuts {
        let old = path.with_file_name(format!("{BEFORE}.lnk"));
        if every_link || path.exists() || old.exists() {
            shortcut(&exe, path).with_context(|| format!("crear {}", path.display()))?;
        }
    }
    register(places, &exe)?;
    forget_old(places);
    Ok(())
}

/// Quita lo que quedó con el nombre viejo. Lo que esté en uso, la próxima vez. Si alguien guardó algo
/// más en esa carpeta, queda.
fn forget_old(places: &Places) {
    for path in &places.shortcuts {
        let _ = fs::remove_file(path.with_file_name(format!("{BEFORE}.lnk")));
    }
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&places.old_registry)) };
    clean(&places.old_folder);
    let _ = fs::remove_file(places.old_exe());
    let _ = fs::remove_dir(&places.old_folder);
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

/// Al abrir: borra lo que dejó la actualización anterior y corrige la versión que muestra Windows. Una
/// copia instalada con el nombre viejo se muda. Devuelve el programa con el que hay que seguir.
pub fn settle(exe: &Path, updated: bool) -> PathBuf {
    if let Some(folder) = exe.parent() {
        clean(folder);
    }
    let Ok(places) = Places::usual() else { return exe.into() };
    if places.exe() == exe {
        forget_old(&places);
        if updated {
            let _ = register(&places, exe);
        }
    } else if places.old_exe() == exe {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        match put(&places, false) {
            Ok(()) => return places.exe(),
            Err(e) => guard::log(&format!("no se pudo mudar la instalación: {e:#}")), // Sigue donde está.
        }
    }
    exe.into()
}

fn clean(folder: &Path) {
    for file in fs::read_dir(folder).into_iter().flatten().flatten().filter(|f| is_leftover(&f.path())) {
        let _ = fs::remove_file(file.path());
    }
}

/// El programa puede estar en Descargas o en el escritorio: solo cuentan los nombres propios.
fn is_leftover(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // Una versión anterior, al pasar a esta, deja la suya apartada con el nombre viejo.
    let own = name.strip_prefix("Parlanda").or(name.strip_prefix(BEFORE));
    let id = own.and_then(|rest| rest.strip_prefix("-vieja-").or(rest.strip_prefix("-nueva-")));
    let id = id.and_then(|rest| rest.strip_suffix(".exe"));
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
    let question = "¿Desinstalar Parlanda?\n\nTus grupos guardados se conservan en %APPDATA%\\Parlanda, \
                    por si la vuelves a instalar.";
    if guard::message(question, MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Ok(());
    }
    remove(&Places::usual()?)
}

fn remove(places: &Places) -> Result<()> {
    forget_old(places);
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
        Com::{COINIT_MULTITHREADED, STGM_READ},
        Registry::{RRF_RT_REG_SZ, RegGetValueW},
    };

    #[test]
    fn usual_places_exist() {
        let places = Places::usual().unwrap();
        assert!(places.exe().ends_with(r"AppData\Local\Programs\Parlanda\Parlanda.exe"), "{:?}", places.exe());
        assert!(places.shortcuts.iter().all(|p| p.parent().unwrap().is_dir()), "{:?}", places.shortcuts);
    }

    #[test]
    fn only_its_own_leftovers_are_deleted() {
        assert!(is_leftover(Path::new(r"C:\x\Parlanda-vieja-123.exe")) && is_leftover(Path::new("DSLite-nueva-9.exe")));
        for other in ["Parlanda.exe", "DSLite.exe", "Parlanda-vieja-.exe", "Parlanda-vieja-foto.exe", "vieja-123.exe", "Parlanda-vieja-1.txt"] {
            assert!(!is_leftover(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn a_failed_swap_keeps_the_program() {
        let folder = std::env::temp_dir().join(format!("parlanda cambio {}", std::process::id()));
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

    /// Con qué comando se desinstala, según el registro.
    fn read(key: &str) -> Option<String> {
        let (mut text, mut size) = ([0u16; 512], 1024);
        let (key, name) = (HSTRING::from(key), HSTRING::from("UninstallString"));
        let into = Some(text.as_mut_ptr().cast());
        let result =
            unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &name, RRF_RT_REG_SZ, None, into, Some(&mut size)) };
        result.is_ok().then(|| String::from_utf16_lossy(&text[..size as usize / 2 - 1]))
    }

    #[test]
    fn installs_updates_and_leaves_nothing_behind() {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let base = std::env::temp_dir().join(format!("parlanda prueba {}", std::process::id()));
        let places = Places {
            folder: base.join("Programs").join("Parlanda"),
            shortcuts: vec![base.join("uno").join("Parlanda.lnk"), base.join("dos").join("Parlanda.lnk")],
            registry: format!(r"Software\Parlanda-prueba-{}", std::process::id()),
            old_folder: base.join("Programs").join(BEFORE),
            old_registry: format!(r"Software\Parlanda-prueba-{}-antes", std::process::id()),
        };
        // Como la dejó la 0.10.1, con algo que guardó el usuario en la misma carpeta.
        fs::create_dir_all(&places.old_folder).unwrap();
        for file in ["DSLite.exe", "DSLite-vieja-7.exe", "apuntes.txt"] {
            fs::write(places.old_folder.join(file), file).unwrap();
        }
        let old = Places { registry: places.old_registry.clone(), ..places };
        register(&old, &old.old_exe()).unwrap();
        assert!(read(&old.registry).is_some());
        let places = Places { registry: old.registry.replace("-antes", ""), ..old };
        for path in &places.shortcuts {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        fs::write(places.shortcuts[0].with_file_name("DSLite.lnk"), "de la 0.9.0").unwrap();
        // Al mudarse sola no agrega el acceso que el usuario había borrado.
        put(&places, false).unwrap();
        assert!(places.shortcuts[0].exists() && !places.shortcuts[1].exists());
        assert!(!places.shortcuts[0].with_file_name("DSLite.lnk").exists() && read(&places.old_registry).is_none());
        let left: Vec<_> = fs::read_dir(&places.old_folder).unwrap().flatten().map(|f| f.file_name()).collect();
        assert_eq!(left, ["apuntes.txt"]);
        fs::remove_file(places.old_folder.join("apuntes.txt")).unwrap();
        put(&places, true).unwrap();
        assert!(!places.old_folder.exists() && places.shortcuts[1].exists()); // Encima de una instalada: queda una sola, y la anterior aparte.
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
        assert_eq!(read(&places.registry).unwrap(), format!("\"{}\" {UNINSTALL}", places.exe().display()));

        remove(&places).unwrap();
        assert!(places.shortcuts.iter().all(|p| !p.exists()) && read(&places.registry).is_none());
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
