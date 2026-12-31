//! Teclas que sirven aunque la ventana activa sea otra, como un juego. Se consulta el estado del
//! teclado en vez de interceptarlo: el juego recibe la tecla igual y nada puede demorarla.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyNameTextW, MAPVK_VK_TO_CHAR, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW},
    WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

use crate::net::Room;

const TICK: Duration = Duration::from_millis(10);
const ESCAPE: u16 = 0x1B;
/// Mayúsculas, Ctrl y Alt, de cada lado.
const MODIFIERS: std::ops::RangeInclusive<u16> = 0xA0..=0xA5;
const MOST: usize = 3;

/// Una tecla, un botón del mouse o varias a la vez, por su código de Windows.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Combo(Vec<u16>);

/// Lo que se puede hacer sin salir del juego.
#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Keys {
    /// Con esta asignada, solo se habla mientras se la aprieta.
    pub talk: Option<Combo>,
    pub mute: Option<Combo>,
    pub whisper: Option<Combo>,
}

fn is_down(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key.into()) < 0 }
}

impl Combo {
    pub fn is_escape(&self) -> bool {
        self.0 == [ESCAPE]
    }

    fn is_held(&self) -> bool {
        !self.0.is_empty() && self.0.iter().all(|key| is_down(*key))
    }

    /// Si apretarla escribe algo en un campo de texto.
    pub fn types(&self) -> bool {
        let writes = |key: &u16| unsafe { MapVirtualKeyW((*key).into(), MAPVK_VK_TO_CHAR) } != 0;
        let command = |key: &u16| (0xA2..=0xA5).contains(key);
        self.0.iter().any(writes) && !self.0.iter().any(command)
    }

    pub fn name(&self) -> String {
        self.0.iter().map(|key| key_name(*key)).collect::<Vec<_>>().join(" + ")
    }
}

fn key_name(key: u16) -> String {
    match key {
        0x04 => return "Botón central".into(),
        0x05 => return "Botón 4 del mouse".into(),
        0x06 => return "Botón 5 del mouse".into(),
        0x13 => return "Pausa".into(),
        0x20 => return "Espacio".into(),
        0x2C => return "Impr Pant".into(),
        0x70..=0x87 => return format!("F{}", key - 0x6F),
        _ => {}
    }
    let mut name = [0; 48];
    let length = unsafe {
        let scan = MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX);
        // Flechas, Inicio, Supr y demás comparten código con el teclado numérico.
        let extended = scan >> 8 != 0 || matches!(key, 0x21..=0x28 | 0x2D | 0x2E);
        GetKeyNameTextW(((scan & 0xFF) << 16 | (extended as u32) << 24) as i32, &mut name)
    };
    match length {
        1.. => String::from_utf16_lossy(&name[..length as usize]),
        _ => format!("Tecla {key}"),
    }
}

/// Espera a que elijan una tecla o combinación.
pub struct Recorder {
    /// Ya estaban apretadas al empezar.
    ignored: Vec<u16>,
    pressed: Vec<u16>,
}

impl Recorder {
    pub fn start() -> Self {
        Self { ignored: all_down(), pressed: Vec::new() }
    }

    /// Lo elegido, cuando empiezan a soltarlo.
    pub fn poll(&mut self) -> Option<Combo> {
        self.step(&all_down())
    }

    fn step(&mut self, down: &[u16]) -> Option<Combo> {
        self.ignored.retain(|key| down.contains(key));
        for key in down {
            if self.pressed.len() < MOST && !self.pressed.contains(key) && !self.ignored.contains(key) {
                self.pressed.push(*key);
            }
        }
        if self.pressed.iter().all(|key| down.contains(key)) {
            return None;
        }
        self.pressed.sort_by_key(|key| !MODIFIERS.contains(key));
        Some(Combo(std::mem::take(&mut self.pressed)))
    }
}

/// Todo menos los botones principales del mouse, la tecla Windows y los códigos que repiten a otro.
fn all_down() -> Vec<u16> {
    let usable = |key: &u16| !matches!(key, 0x01..=0x03 | 0x10..=0x12 | 0x5B | 0x5C | 0xE7);
    (0x04..0xFF).filter(usable).filter(|key| is_down(*key)).collect()
}

/// Atiende las teclas elegidas mientras se está en una sala; se detiene al soltarlo.
pub struct Hotkeys {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hotkeys {
    pub fn start(room: Arc<Room>, keys: Keys) -> Option<Self> {
        if keys == Keys::default() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let thread = thread::Builder::new().name("teclas".into()).spawn(move || {
            let mic = &room.mic;
            // La M de un mensaje no silencia a nadie.
            let writing = |combo: &Combo| combo.types() && mic.writing.load(Relaxed) && is_our_window_in_front();
            let held = |combo: &Option<Combo>| combo.as_ref().is_some_and(|c| c.is_held() && !writing(c));
            let mut muting = true; // Si ya venía apretada, no cuenta.
            while !done.load(Relaxed) {
                let talk = mic.talk.swap(held(&keys.talk), Relaxed);
                let whisper = mic.whisper.swap(held(&keys.whisper), Relaxed);
                if talk != mic.talk.load(Relaxed) || whisper != mic.whisper.load(Relaxed) {
                    room.changed();
                }
                let before = std::mem::replace(&mut muting, held(&keys.mute));
                if muting && !before {
                    room.set_muted(!room.muted.load(Relaxed));
                }
                thread::sleep(TICK);
            }
            mic.talk.store(false, Relaxed);
            mic.whisper.store(false, Relaxed);
        });
        Some(Self { stop, thread: Some(thread.expect("crear hilo de teclas")) })
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn is_our_window_in_front() -> bool {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process)) };
    process == std::process::id()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_what_was_held_together() {
        const ENTER: u16 = 0x0D;
        const CTRL: u16 = 0xA2;
        const M: u16 = 0x4D;
        // Enter sigue apretado desde que se eligió la opción.
        let mut recorder = Recorder { ignored: vec![ENTER], pressed: vec![] };
        assert_eq!(recorder.step(&[ENTER]), None);
        assert_eq!(recorder.step(&[]), None);
        assert_eq!(recorder.step(&[M]), None);
        assert_eq!(recorder.step(&[M, CTRL]), None);
        assert_eq!(recorder.step(&[CTRL]), Some(Combo(vec![CTRL, M])));
        assert_eq!(recorder.step(&[ENTER]), None, "suelto, vuelve a servir");
        assert_eq!(recorder.step(&[]), Some(Combo(vec![ENTER])));
    }

    #[test]
    fn names_and_typing() {
        assert_eq!(Combo(vec![0x77]).name(), "F8");
        assert_eq!(Combo(vec![0x05]).name(), "Botón 4 del mouse");
        assert!(Combo(vec![0xA2, 0x4D]).name().ends_with(" + M"));
        assert_ne!(key_name(0x26), key_name(0x68), "la flecha no es el 8 numérico");
        assert!(Combo(vec![0x4D]).types() && Combo(vec![0xA0, 0x4D]).types());
        assert!(!Combo(vec![0x77]).types() && !Combo(vec![0x05]).types() && !Combo(vec![0xA2, 0x4D]).types());
    }
}
