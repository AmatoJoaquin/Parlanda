//! Que la app no se caiga, y si se cae, que vuelva sola a la sala.

use std::{
    fs::{self, OpenOptions},
    io::Write,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError},
        System::{SystemInformation::GetLocalTime, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    core::{HSTRING, PCWSTR, w},
};

use crate::{config, install};

/// Argumentos con los que el guardián abre la app.
pub const APP: &str = "--app";
const RETURN: &str = "--volver";
/// Con este la versión nueva se abre a sí misma, y con él también a la app.
pub const UPDATED: &str = "--actualizada";
/// Se abre aunque ya haya otra: al instalar, la anterior todavía se está cerrando.
pub const ANOTHER: &str = "--otra";
/// Código de salida ante un error del que conviene recuperarse; es el que usa Rust.
pub const FAILED: i32 = 101;
/// Código de salida para seguir con la versión que se acaba de descargar.
pub const REPLACED: i32 = 102;
/// Existe mientras la app está abierta. Conserva el nombre viejo para no abrirse junto a una versión
/// anterior, que mira este mismo.
const RUNNING: PCWSTR = w!("DSLite-abierta");

/// Por qué el guardián volvió a abrir la app.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Return {
    Crash,
    Update,
}

pub fn is_return() -> Option<Return> {
    let has = |wanted: &str| std::env::args().any(|arg| arg == wanted);
    if has(RETURN) { Some(Return::Crash) } else { has(UPDATED).then_some(Return::Update) }
}

/// Abre la app y la vuelve a abrir si se cae. Es un proceso aparte, que casi no ocupa memoria,
/// porque de una falla del driver de video no se vuelve desde adentro.
pub fn supervise(updated: bool) -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let exe = install::settle(&exe, updated);
    let mut falls: Vec<Instant> = Vec::new();
    loop {
        let mut app = Command::new(&exe);
        app.arg(APP);
        if !falls.is_empty() {
            app.arg(RETURN);
        } else if updated {
            app.arg(UPDATED);
        }
        let code = app.status()?.code().unwrap_or_default();
        if code == REPLACED {
            // En el mismo lugar ya está el programa nuevo, que trae su propio guardián.
            Command::new(&exe).arg(UPDATED).spawn()?;
            return Ok(());
        }
        if !fell(code) {
            return Ok(());
        }
        log(&format!("la app se cayó con el código {code:#X}"));
        falls.retain(|at| at.elapsed() < Duration::from_secs(60));
        falls.push(Instant::now());
        if falls.len() > 3 {
            message(
                "Parlanda se cerró varias veces seguidas y no se pudo recuperar.\n\n\
                 El detalle quedó en la carpeta %APPDATA%\\Parlanda, en errores.txt.",
                MB_OK | MB_ICONWARNING,
            );
            return Ok(());
        }
    }
}

/// Una caída, y no un cierre normal ni que la terminaron a propósito: el Administrador de tareas
/// deja un 1 y PowerShell un -1.
fn fell(code: i32) -> bool {
    // Los errores graves de Windows empiezan con C; las excepciones de C++ de un driver, con E.
    code == FAILED || matches!(code as u32 >> 28, 0xC | 0xE)
}

/// Pasa por delante de juegos y programas normales. No usa "tiempo real", que puede trabar
/// Windows entero; el audio tiene además su propia prioridad multimedia.
pub fn raise_priority() {
    unsafe {
        if let Err(e) = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) {
            log(&format!("sin prioridad alta: {e}"));
        }
        // Con un juego tapando la ventana, Windows 11 ahorra energía a costa de los tiempos: baja
        // la velocidad y la precisión de los relojes. Esto lo desactiva para esta app.
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let size = size_of_val(&state) as u32;
        // Windows 10 no conoce la segunda opción, y tampoco la necesita.
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const state).cast(), size);
    }
}

/// Avisa a otros procesos que la app está abierta, hasta que termine.
pub fn announce() {
    // No se cierra a propósito: Windows lo suelta cuando termina el proceso.
    let _ = unsafe { CreateMutexW(None, false, RUNNING) };
}

/// Si Parlanda ya está abierta la trae al frente: dos a la vez se pisarían los grupos guardados.
/// Si no lo está, lo deja anotado hasta que termine este proceso.
pub fn already_open() -> bool {
    finds_another(RUNNING, Duration::from_secs(10), show_window)
}

fn finds_another(name: PCWSTR, patience: Duration, show: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    loop {
        let handle = unsafe { CreateMutexW(None, false, name) };
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            return false;
        }
        let _ = handle.map(|handle| unsafe { CloseHandle(handle) });
        if show() {
            return true;
        }
        // Sin ventana a la vista, la otra se está abriendo o cerrando. Si no termina, está trabada.
        if started.elapsed() > patience {
            return false;
        }
        sleep(Duration::from_millis(100));
    }
}

fn show_window() -> bool {
    unsafe {
        // Con la clase que usa winit: una carpeta abierta también se puede llamar así.
        // Hasta la 0.9.0 la ventana se llamaba "DSLite", y puede haber una de esas abierta.
        let find = |title| FindWindowW(w!("Window Class"), title);
        let Ok(window) = find(w!("Parlanda")).or_else(|_| find(w!("DSLite"))) else { return false };
        if !IsWindowVisible(window).as_bool() {
            return false;
        }
        if IsIconic(window).as_bool() {
            let _ = ShowWindowAsync(window, SW_RESTORE);
        }
        let _ = SetForegroundWindow(window);
        true
    }
}

pub fn is_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, RUNNING) }
        .map(|handle| unsafe { CloseHandle(handle) })
        .is_ok()
}

/// Deja escrito qué falló antes de que el proceso termine.
pub fn log_panics() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(&format!("{info}"));
        usual(info);
    }));
}

pub fn log(text: &str) {
    eprintln!("[guardia] {text}");
    let Some(path) = config::folder().map(|folder| folder.join("errores.txt")) else { return };
    if fs::metadata(&path).is_ok_and(|file| file.len() > 200_000) {
        let _ = fs::remove_file(&path);
    }
    let t = unsafe { GetLocalTime() };
    let date = format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let _ = path.parent().map(fs::create_dir_all);
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{date} v{} {text}", env!("CARGO_PKG_VERSION"));
    }
}

pub fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Parlanda"), style) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_real_crashes_reopen_the_app() {
        for code in [FAILED, 0xC000_0005u32 as i32, 0xC000_0409u32 as i32, 0xE06D_7363u32 as i32] {
            assert!(fell(code), "{code:#X}");
        }
        for code in [0, 1, -1, REPLACED, 0x4000_0015] {
            assert!(!fell(code), "{code:#X}");
        }
    }

    #[test]
    fn a_second_window_is_not_opened() {
        let name = HSTRING::from(format!("Parlanda-prueba-{}", std::process::id()));
        let name = PCWSTR(name.as_ptr());
        let patience = Duration::from_millis(500);
        let other = unsafe { CreateMutexW(None, false, name) }.unwrap();
        assert!(finds_another(name, patience, || true), "hay una a la vista");
        assert!(!finds_another(name, patience, || false), "una trabada no impide abrir");
        // La otra termina de cerrarse mientras se la espera.
        let closing = || unsafe { CloseHandle(other) }.is_err();
        assert!(!finds_another(name, Duration::from_secs(60), closing));
        assert!(finds_another(name, patience, || true), "ahora la abierta es esta");
    }

    #[test]
    fn priority_is_high_but_not_realtime() {
        raise_priority();
        assert_eq!(unsafe { GetPriorityClass(GetCurrentProcess()) }, HIGH_PRIORITY_CLASS.0);
    }
}
