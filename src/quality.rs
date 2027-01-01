//! Cuántos bits usa un video. Los FPS no se tocan: si la conexión no da abasto baja la calidad,
//! rápido, y vuelve de a poco.

use std::time::{Duration, Instant};

pub const MIN_BITRATE: u32 = 800_000;
/// Con lo que se empieza, entre todos los que miran: entra en casi cualquier conexión, y si sobra
/// llega al máximo en menos de dos segundos.
const START: u32 = 6_000_000;
/// Cuánto se recuerda hasta dónde llegó la conexión. Al empezar hay atrasos que no son por falta de
/// internet: lo de esos primeros segundos se vuelve a probar antes.
const MEMORY: Duration = Duration::from_secs(30);
const FIRST_MEMORY: Duration = Duration::from_secs(8);
const FIRST: Duration = Duration::from_secs(5);

// shortcut: hay una sola calidad para todos, así que manda la conexión más lenta; si molesta,
// habrá que codificar una segunda versión.
pub struct Quality {
    pub target: u32,
    /// Con menos que esto ya no se entiende nada.
    pub least: u32,
    pub bitrate: u32,
    changed: Instant,
    viewers: usize,
    /// Todavía no se sabe cuánto entra: sube rápido hasta el primer atraso.
    starting: bool,
    /// Cuándo se empezó a probar cuánto entra.
    pub since: Instant,
    /// Con cuánto se atrasó la última vez, y hasta cuándo recordarlo.
    ceiling: Option<(u32, Instant)>,
    /// Tamaño que se está enviando.
    pub size: Option<(u32, u32)>,
}

impl Quality {
    /// `indirect`: alguno mira por un relay, que da poco y guarda segundos de video en la cola. Empieza
    /// por lo mínimo.
    pub fn new(target: u32, least: u32, viewers: usize, indirect: bool) -> Self {
        let start = if indirect { least } else { (target / 3).min(START / viewers.max(1) as u32) };
        let bitrate = start.max(least).min(target);
        let now = Instant::now();
        Self { target, least, bitrate, changed: now, viewers, starting: true, since: now, ceiling: None, size: None }
    }

    /// Nadie la usó todavía: está como recién creada con ese máximo.
    pub fn is_new(&self, target: u32) -> bool {
        self.viewers == 0 && self.bitrate == Self::new(target, self.least, 0, false).bitrate
    }

    /// Cambia lo máximo que puede usar y entre cuántos se reparte. `true` si hay que bajar ya; para
    /// subir, sube de a poco.
    pub fn aim(&mut self, target: u32, viewers: usize, indirect: bool, now: Instant) -> bool {
        let before = self.bitrate;
        if viewers != self.viewers {
            // La subida es una sola: lo que entraba para dos, entre tres es menos para cada uno.
            let share = |bitrate: u32| (bitrate as u64 * self.viewers.max(1) as u64 / viewers.max(1) as u64) as u32;
            self.ceiling = self.ceiling.map(|(bitrate, until)| (share(bitrate), until));
            if viewers > self.viewers {
                self.bitrate = if indirect { self.least } else { share(self.bitrate).max(self.least) };
                (self.starting, self.since, self.changed) = (true, now, now);
            }
            self.viewers = viewers;
        }
        self.target = target;
        self.bitrate = self.bitrate.min(target);
        self.bitrate < before
    }

    /// El bitrate nuevo, si hay que cambiarlo.
    pub fn adapt(&mut self, slow: bool, now: Instant) -> Option<u32> {
        let limit = match self.ceiling {
            // Un poco por debajo de donde se atrasó: así no vuelve a fallar cada pocos segundos.
            Some((bitrate, until)) if now < until => bitrate as f32 * 0.95,
            _ => f32::MAX,
        };
        let bitrate = self.bitrate as f32;
        let (next, wait) = match () {
            _ if slow => (bitrate * 0.75, 500),
            _ if bitrate >= limit => (bitrate * 1.03, 3000),
            _ if self.starting => ((bitrate * 1.5).min(limit), 500),
            _ => ((bitrate * 1.15).min(limit), 1000),
        };
        let next = (next as u32).clamp(self.least.min(self.target), self.target);
        if now.duration_since(self.changed) < Duration::from_millis(wait) || next == self.bitrate {
            return None;
        }
        if slow {
            let memory = if now.duration_since(self.since) < FIRST { FIRST_MEMORY } else { MEMORY };
            self.ceiling = Some((self.bitrate, now + memory));
            self.starting = false;
        }
        (self.bitrate, self.changed) = (next, now);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: u32 = 8_000_000;

    /// Pasa `seconds` a 60 cuadros con una conexión donde entran `fits` bits por segundo para cada uno.
    /// Devuelve cuántas veces se atrasó y con cuánto terminó.
    fn live(quality: &mut Quality, at: &mut Instant, seconds: u32, fits: u32) -> (u32, u32) {
        let mut falls = 0;
        for _ in 0..seconds * 60 {
            *at += Duration::from_micros(16_667);
            let before = quality.bitrate;
            quality.adapt(before > fits, *at);
            falls += (quality.bitrate < before) as u32;
        }
        (falls, quality.bitrate)
    }

    #[test]
    fn starts_low_and_climbs_fast() {
        let (mut quality, mut at) = (Quality::new(MAX, MIN_BITRATE, 1, false), Instant::now());
        assert!(quality.bitrate < 3_000_000);
        assert_eq!(live(&mut quality, &mut at, 2, u32::MAX), (0, MAX), "sobra conexión");
        assert!(Quality::new(MAX, MIN_BITRATE, 3, false).bitrate * 3 <= START);
        assert_eq!(Quality::new(500_000, MIN_BITRATE, 9, false).bitrate, 500_000, "nunca más que lo que le toca");
    }

    #[test]
    fn remembers_how_far_the_link_goes() {
        let (mut quality, mut at) = (Quality::new(MAX, MIN_BITRATE, 1, false), Instant::now());
        live(&mut quality, &mut at, 10, 4_000_000);
        let (falls, bitrate) = live(&mut quality, &mut at, 25, 4_000_000);
        assert!(falls <= 3 && bitrate > 2_800_000, "{falls} caídas, {bitrate}");
        // Si la conexión mejora, no se queda abajo.
        assert_eq!(live(&mut quality, &mut at, 45, u32::MAX).1, MAX);
    }

    #[test]
    fn drops_fast_to_the_least() {
        let (mut quality, mut at) = (Quality::new(MAX, MIN_BITRATE, 1, false), Instant::now());
        live(&mut quality, &mut at, 3, u32::MAX);
        assert_eq!(quality.adapt(true, at + Duration::from_millis(600)), Some(6_000_000));
        assert_eq!(quality.adapt(true, at + Duration::from_millis(700)), None, "espera a que haga efecto");
        at += Duration::from_secs(1);
        assert_eq!(live(&mut quality, &mut at, 6, 0).1, MIN_BITRATE);
        // Con muchos mirando toca menos que ese mínimo, y no por eso se cae.
        let mut quality = Quality::new(200_000, MIN_BITRATE, 49, false);
        assert_eq!(live(&mut quality, &mut at, 3, 0).1, 200_000);
    }

    #[test]
    fn one_more_viewer_shares_the_upload() {
        let (mut quality, mut at) = (Quality::new(MAX, MIN_BITRATE, 0, false), Instant::now());
        assert!(quality.is_new(MAX));
        assert!(!quality.aim(MAX, 1, false, at), "el primero no reparte con nadie");
        live(&mut quality, &mut at, 3, u32::MAX);
        assert!(!quality.is_new(MAX));
        assert!(quality.aim(MAX, 2, false, at));
        assert_eq!(quality.bitrate, MAX / 2);
        assert!(!quality.aim(MAX, 2, false, at), "solo al entrar");
        assert!(!quality.aim(MAX, 1, false, at), "si alguien se va, sube sola");
        assert!(quality.aim(MAX / 4, 1, false, at) && quality.bitrate == MAX / 4);
        assert!(quality.aim(MAX, 2, true, at) && quality.bitrate == MIN_BITRATE, "llega alguien por un relay");
        assert_eq!(Quality::new(MAX, MIN_BITRATE, 1, true).bitrate, MIN_BITRATE);
    }
}
