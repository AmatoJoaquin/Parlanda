//! Cuántos bits usa un video y a quién le toca cada versión. A quien no le llega la principal pasa a
//! otra, liviana, sin tocar la de los demás: la principal solo baja si se atrasan todos, porque
//! entonces lo que falta es subida de quien comparte. Los FPS no se bajan en ninguna.

use std::{
    collections::VecDeque,
    ops::DerefMut,
    time::{Duration, Instant},
};

pub const MIN_BITRATE: u32 = 800_000;
/// Con lo que se empieza, entre todos los que miran: entra en casi cualquier conexión, y si sobra
/// llega al máximo en menos de dos segundos.
const START: u32 = 6_000_000;
/// Cuánto se recuerda hasta dónde llegó la conexión. Al empezar hay atrasos que no son por falta de
/// internet: lo de esos primeros segundos se vuelve a probar antes.
const MEMORY: Duration = Duration::from_secs(30);
const FIRST_MEMORY: Duration = Duration::from_secs(8);
const FIRST: Duration = Duration::from_secs(5);

/// La de una de las versiones.
// shortcut: todos los que no llegan a la principal comparten una sola, así que entre ellos manda la
// conexión más lenta; resolverlo exige codificar una por persona.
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

    /// Lo que se bajó no era por falta de internet: vuelve a subir rápido.
    pub fn forget(&mut self) {
        (self.ceiling, self.starting) = (None, true);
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

/// Milisegundos en las unidades de las horas de este módulo.
pub const MS: i64 = 10_000;
/// Retraso, por encima del normal de esa conexión, con el que se nota que no da abasto...
const SLOW: i64 = 80 * MS;
/// ...y con el que se dejan de enviar cuadros hasta que se ponga al día.
const LATE: i64 = 250 * MS;
/// Lo mismo por un relay: ahí la cola no tiene límite y la voz espera en ella.
const LATE_INDIRECT: i64 = 50 * MS;
/// Lo que puede variar la ida y vuelta sin que cuente como un cambio.
const EVEN: i64 = 10 * MS;
/// Cuadros atrasados, descontando los que van bien, para pasar a la liviana: un segundo y medio. Un
/// tirón suelto no alcanza.
const STRAIN: u32 = 90;
/// Lo que tiene que andar bien en la liviana para volver a probar con la principal. Se duplica cada vez
/// que no le alcanza.
const WAIT: i64 = 10_000 * MS;
const LONGEST_WAIT: i64 = 300_000 * MS;

/// Lo enviado a quien mira. Es la única forma de ver el retraso que se acumula en la red y no en
/// este equipo.
pub struct Link {
    /// Hora de cada cuadro que todavía no confirmó.
    pending: VecDeque<i64>,
    /// Lo que tarda una confirmación cuando la conexión está libre.
    usual: i64,
    /// La ida y vuelta, y desde cuándo no cambia. Si otra descarga o un cambio de camino la alargan, todo
    /// sigue llegando: tomarlo por falta de internet llevaba la calidad al mínimo.
    rtt: i64,
    steady: i64,
    /// La conexión pasa por un relay.
    pub indirect: bool,
    /// Solo se puede empezar, o retomar tras un salto, desde un cuadro completo.
    waiting_key: bool,
    /// Recibe la versión liviana.
    pub light: bool,
    /// Cambió de versión: lo que tarde en ponerse al día no es culpa de la nueva.
    moved: bool,
    strain: u32,
    /// Cuándo se atrasó por última vez, o cambió de versión.
    calm: i64,
    wait: i64,
}

#[derive(Default, Debug, PartialEq)]
pub struct Delivery {
    /// Hay que enviarle este cuadro.
    pub send: bool,
    pub slow: bool,
    pub wants_key: bool,
    /// Parecía falta de internet y era un camino más largo.
    pub longer: bool,
}

impl Link {
    /// `rtt`: la ida y vuelta medida antes de mandar video. Sin esa referencia, en una conexión muy
    /// lenta se juntarían segundos de video antes de la primera confirmación.
    pub fn new(rtt: Duration, indirect: bool) -> Self {
        let rtt = units(rtt);
        Self {
            pending: VecDeque::new(),
            usual: rtt,
            rtt,
            steady: 0,
            indirect,
            waiting_key: true,
            light: indirect,
            moved: false,
            // Si no le alcanza desde el principio, se nota antes.
            strain: STRAIN / 2,
            calm: 0,
            wait: 0,
        }
    }

    /// Lo normal se aprende de lo que tardó cada cuadro en confirmarse, y no de cuánto lleva esperando
    /// el que sigue: con alguien lejos eso daba de menos, y su conexión parecía lenta siempre.
    pub fn confirm(&mut self, count: usize, now: i64) {
        for sent in self.pending.drain(..count.min(self.pending.len())) {
            // Sube de a poco por si cambió el camino: si no, uno más largo parecería lento siempre.
            self.usual = (now - sent).min(self.usual + MS / 30);
        }
    }

    /// Por dónde va ahora: puede empezar por un relay y pasar a directa, o al revés.
    pub fn path(&mut self, rtt: Duration, indirect: bool, now: i64) {
        self.indirect = indirect;
        if (units(rtt) - self.rtt).abs() > EVEN {
            (self.rtt, self.steady) = (units(rtt), now);
        }
    }

    /// Qué hacer con un cuadro de su versión, hecho a la hora `time`.
    pub fn send(&mut self, key: bool, time: i64, now: i64) -> Delivery {
        let mut delivery = self.judge(key, now);
        // Ya se bajó la calidad y la ida y vuelta sigue igual: no es una cola, que se habría vaciado.
        if delivery.slow && !self.indirect && self.rtt > self.usual + EVEN && now - self.steady > 1000 * MS {
            self.usual = self.rtt;
            delivery = Delivery { longer: true, ..self.judge(key, now) };
        }
        if delivery.send {
            (self.waiting_key, self.moved) = (false, false);
            self.pending.push_back(time);
        }
        if delivery.slow {
            (self.strain, self.calm) = ((self.strain + 1).min(STRAIN * 2), now);
        } else {
            self.strain = self.strain.saturating_sub(1);
        }
        delivery
    }

    fn judge(&mut self, key: bool, now: i64) -> Delivery {
        let late = self.pending.front().map_or(0, |oldest| now - oldest);
        if self.waiting_key && !key {
            // Hasta que no se ponga al día, un cuadro completo solo empeora las cosas.
            let ready = self.pending.len() <= 1;
            return Delivery { send: false, slow: !ready && !self.moved, wants_key: ready, ..Delivery::default() };
        }
        if late > self.usual + if self.indirect { LATE_INDIRECT } else { LATE } {
            self.waiting_key = true;
            return Delivery { send: false, slow: !self.moved, ..Delivery::default() };
        }
        Delivery { send: true, slow: late > self.usual + SLOW, ..Delivery::default() }
    }

    fn switch(&mut self, light: bool, now: i64) {
        (self.light, self.waiting_key, self.moved) = (light, true, true);
        (self.strain, self.calm) = (0, now);
    }
}

fn units(time: Duration) -> i64 {
    time.as_nanos() as i64 / 100
}

/// Pasa a la liviana a quien no da abasto, y de vuelta a la principal a quien ya puede. `full`: la
/// liviana llegó a los mismos bits que la principal.
pub fn sort(links: &mut [impl DerefMut<Target = Link>], full: bool, now: i64) {
    for link in links.iter_mut().filter(|link| link.indirect && !link.light) {
        link.switch(true, now);
    }
    let main = || links.iter().filter(|link| !link.light);
    let strained = main().any(|link| link.strain >= STRAIN);
    // Si les pasa a todos, cambiarlos de versión no arregla nada: baja la principal.
    let everyone = main().all(|link| link.strain >= STRAIN / 2);
    for link in links.iter_mut().filter(|link| strained && !link.light) {
        if everyone {
            link.strain = STRAIN / 3;
        }
        if link.strain < STRAIN {
            continue;
        }
        link.wait = (link.wait * 2).clamp(WAIT, LONGEST_WAIT);
        link.switch(true, now);
    }
    if strained {
        return;
    }
    // Si solo se atrasan otros, el límite es de ellos. Si se atrasan todos, es de quien comparte.
    let held = |wait: i64, calm: i64| {
        links.iter().any(|other| other.light && (other.indirect || other.calm > calm && now - other.calm < wait))
    };
    let ready = links.iter().position(|link| {
        let rested = now - link.calm >= link.wait && (full || held(link.wait, link.calm));
        link.light && !link.indirect && (link.wait == 0 || rested)
    });
    if let Some(ready) = ready {
        links[ready].switch(false, now);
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
        assert!(!quality.aim(MAX, 1, false, at), "el primero no reparte con nadie");
        live(&mut quality, &mut at, 3, u32::MAX);
        assert!(quality.aim(MAX, 2, false, at));
        assert_eq!(quality.bitrate, MAX / 2);
        assert!(!quality.aim(MAX, 2, false, at), "solo al entrar");
        assert!(!quality.aim(MAX, 1, false, at), "si alguien se va, sube sola");
        assert!(quality.aim(MAX / 4, 1, false, at) && quality.bitrate == MAX / 4);
        assert!(quality.aim(MAX, 2, true, at) && quality.bitrate == MIN_BITRATE, "llega alguien por un relay");
        assert_eq!(Quality::new(MAX, MIN_BITRATE, 1, true).bitrate, MIN_BITRATE);
    }

    /// Un segundo con cada cuadro confirmado `lag` ms después de enviado.
    fn second(link: &mut Link, at: &mut i64, lag: i64) -> u32 {
        let mut slow = 0;
        for _ in 0..60 {
            *at += 1000 * MS / 60;
            let arrived = link.pending.iter().filter(|sent| *at - **sent >= lag * MS).count();
            link.confirm(arrived, *at);
            let delivery = link.send(false, *at, *at);
            if delivery.wants_key {
                link.send(true, *at, *at);
            }
            slow += delivery.slow as u32;
        }
        slow
    }

    fn direct() -> Link {
        Link::new(Duration::from_millis(40), false)
    }

    /// Otra descarga alarga la ida y vuelta, y todo sigue llegando: no falta internet.
    #[test]
    fn a_longer_path_is_not_a_slow_one() {
        let (mut link, mut at) = (direct(), 0);
        assert_eq!(second(&mut link, &mut at, 40), 0);
        link.path(Duration::from_millis(390), false, at);
        second(&mut link, &mut at, 400);
        second(&mut link, &mut at, 400);
        assert_eq!((0..5).map(|_| second(&mut link, &mut at, 400)).sum::<u32>(), 0);
        sort(&mut [&mut link], false, at);
        assert!(!link.light);
    }

    #[test]
    fn only_who_lags_gets_the_light_one() {
        let (mut good, mut bad, mut at) = (direct(), direct(), 0);
        for _ in 0..4 {
            let mut same = at;
            second(&mut good, &mut same, 40);
            second(&mut bad, &mut at, 200);
            sort(&mut [&mut good, &mut bad], false, at);
        }
        assert!(bad.light && !good.light);
        // Un tirón suelto no cambia nada.
        good.send(false, at, at + 200 * MS);
        sort(&mut [&mut good, &mut bad], false, at);
        assert!(!good.light);
    }

    #[test]
    fn comes_back_when_it_can() {
        let (mut link, mut good, mut at) = (direct(), direct(), 0);
        let mut live = |link: &mut Link, lag: i64, seconds: u32, full: bool| {
            for _ in 0..seconds {
                let mut same = at;
                second(&mut good, &mut same, 40);
                second(link, &mut at, lag);
                sort(&mut [&mut *link, &mut good], full, at);
            }
        };
        live(&mut link, 200, 2, false);
        live(&mut link, 40, 30, false);
        assert!(link.light, "la liviana no llegó arriba: la principal tampoco le entra");
        live(&mut link, 40, 1, true);
        assert!(!link.light);
        live(&mut link, 200, 3, false);
        live(&mut link, 40, 15, true);
        assert!(link.light, "la segunda vez espera más");
        live(&mut link, 40, 10, true);
        assert!(!link.light);
    }

    /// Dos en la liviana, y uno solo se atrasa: el otro no se queda esperándolo.
    #[test]
    fn nobody_waits_for_the_slowest() {
        let (mut better, mut worse, mut at) = (direct(), direct(), 0);
        better.switch(true, 0);
        worse.switch(true, 0);
        (better.wait, worse.wait) = (WAIT, WAIT);
        for _ in 0..12 {
            let mut same = at;
            second(&mut better, &mut same, 40);
            second(&mut worse, &mut at, 200);
            sort(&mut [&mut better, &mut worse], false, at);
        }
        assert!(!better.light && worse.light);
    }

    #[test]
    fn when_everyone_lags_nobody_moves() {
        let (mut ana, mut beto, mut at) = (direct(), direct(), 0);
        for _ in 0..10 {
            let mut same = at;
            second(&mut ana, &mut same, 200);
            second(&mut beto, &mut at, 180);
            sort(&mut [&mut ana, &mut beto], false, at);
        }
        assert!(!ana.light && !beto.light);
    }

    #[test]
    fn a_relay_starts_with_the_light_one() {
        let mut link = Link::new(Duration::from_millis(300), true);
        assert!(link.light);
        sort(&mut [&mut link], true, 0);
        assert!(link.light);
        link.path(Duration::from_millis(40), false, 0);
        sort(&mut [&mut link], false, 0);
        assert!(!link.light, "pasó a directa");
    }

    /// Alguien a 150 ms: sus confirmaciones tardan siempre lo mismo, y eso no es atraso.
    #[test]
    fn a_far_viewer_is_not_a_slow_one() {
        let mut link = Link::new(Duration::from_millis(150), false);
        for frame in 0..300 {
            let at = frame * 16 * MS;
            if frame >= 10 {
                link.confirm(1, at);
            }
            let delivery = link.send(frame == 0, at, at);
            assert_eq!(delivery, Delivery { send: true, ..Delivery::default() }, "cuadro {frame}");
        }
    }

    #[test]
    fn late_viewers_skip_ahead() {
        let mut link = Link::new(Duration::from_millis(34), false);
        let send = |link: &mut Link, ms: i64, key| link.send(key, ms * MS, ms * MS);
        let slow = Delivery { slow: true, ..Delivery::default() };
        let ready = Delivery { wants_key: true, ..Delivery::default() };
        let ok = Delivery { send: true, ..Delivery::default() };
        assert_eq!(send(&mut link, 0, false), ready, "empieza con uno completo");
        assert_eq!(send(&mut link, 16, true), ok);
        link.confirm(1, 50 * MS);
        assert_eq!(send(&mut link, 50, false), ok, "34 ms es lo normal en esta conexión");
        assert_eq!(send(&mut link, 90, false), ok);
        assert_eq!(send(&mut link, 170, false), Delivery { send: true, slow: true, ..Delivery::default() }, "se atrasa");
        assert_eq!(send(&mut link, 350, false), slow, "demasiado: se corta");
        assert_eq!(send(&mut link, 360, false), slow, "aún hay en camino");
        link.confirm(3, 370 * MS);
        assert_eq!(send(&mut link, 380, false), ready, "se puso al día");
        assert_eq!(send(&mut link, 390, true), ok);
    }
}
