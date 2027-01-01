//! Cuánto se envía a la vez. BBR3 no llena la cola del router, pero si algo alarga el camino un
//! momento se olvida de lo que entraba, y un video, que nunca pide de más, no se lo hace recordar:
//! con 100 Mbps quedaba para siempre en 2 o 3. Aquí nunca baja de lo que acaba de llegar.

use std::{
    any::Any,
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

use noq_proto::{
    RttEstimator,
    congestion::{Bbr3Config, Controller, ControllerFactory, ControllerMetrics},
};

const SLICE: Duration = Duration::from_millis(250);
/// Tramos de los que se recuerda cuánto llegó: un segundo.
const RECENT: usize = 4;
/// Tramos de los que se recuerda la ida y vuelta más corta: diez segundos.
const LONG: usize = 40;
/// Con la ida y vuelta más larga que eso hay cola en algún lado: no se empuja de más.
const QUEUE: Duration = Duration::from_millis(20);

pub struct Steady;

impl ControllerFactory for Steady {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        let bbr = Arc::new(Bbr3Config::default()).build(now, mtu);
        Box::new(Control {
            bbr,
            since: now,
            arrived: 0,
            lost: 0,
            shortest: Duration::MAX,
            past: VecDeque::new(),
            rate: 0,
            rtt: Duration::ZERO,
        })
    }
}

#[derive(Debug)]
struct Control {
    bbr: Box<dyn Controller>,
    since: Instant,
    arrived: u64,
    lost: u64,
    shortest: Duration,
    /// De cada tramo: bytes por segundo que llegaron y la ida y vuelta más corta.
    past: VecDeque<(u64, Duration)>,
    /// Lo que se puede enviar por segundo aunque BBR diga menos.
    rate: u64,
    rtt: Duration,
}

impl Control {
    fn close_slice(&mut self, now: Instant) {
        let took = now.duration_since(self.since);
        if took < SLICE {
            return;
        }
        self.past.push_front(((self.arrived as f64 / took.as_secs_f64()) as u64, self.shortest));
        self.past.truncate(LONG);
        let best = self.past.iter().take(RECENT).map(|(rate, _)| *rate).max().unwrap_or(0);
        let usual = self.past.iter().map(|(_, rtt)| *rtt).min().unwrap_or(self.rtt);
        let gain = match () {
            _ if self.lost * 20 > self.arrived => 0.7,
            _ if self.shortest > usual + QUEUE => 0.95,
            // Lugar para que la calidad suba sin que parezca atraso.
            _ => 1.3,
        };
        self.rate = (best as f64 * gain) as u64;
        (self.since, self.arrived, self.lost, self.shortest) = (now, 0, 0, Duration::MAX);
    }
}

impl Controller for Control {
    fn on_sent(&mut self, now: Instant, bytes: u64, largest: u64) {
        self.bbr.on_sent(now, bytes, largest);
    }

    fn on_packet_sent(&mut self, now: Instant, bytes: u16, number: u64) {
        self.bbr.on_packet_sent(now, bytes, number);
    }

    fn on_cwnd_limited(&mut self) {
        self.bbr.on_cwnd_limited();
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, number: u64, limited: bool, rtt: &RttEstimator) {
        self.arrived += bytes;
        self.rtt = rtt.get();
        self.shortest = self.shortest.min(now.duration_since(sent));
        self.bbr.on_ack(now, sent, bytes, number, limited, rtt);
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, limited: bool, largest: Option<u64>) {
        self.close_slice(now);
        self.bbr.on_end_acks(now, in_flight, limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, persistent: bool, ecn: bool, lost: u64, largest: u64) {
        self.lost += lost;
        self.bbr.on_congestion_event(now, sent, persistent, ecn, lost, largest);
    }

    fn on_packet_lost(&mut self, lost: u16, number: u64, now: Instant) {
        self.bbr.on_packet_lost(lost, number, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.bbr.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.bbr.on_mtu_update(mtu);
    }

    fn on_ack_frequency_update(&mut self, threshold: u64, delay: Duration) {
        self.bbr.on_ack_frequency_update(threshold, delay);
    }

    fn window(&self) -> u64 {
        // Un poco más que lo que hay en camino, porque las confirmaciones vienen de a varias.
        let enough = self.rate as f64 * (self.rtt.as_secs_f64() + 0.01);
        self.bbr.window().max(enough as u64)
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut metrics = self.bbr.metrics();
        metrics.congestion_window = self.window();
        metrics.pacing_rate = metrics.pacing_rate.map(|rate| rate.max(self.rate));
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self { bbr: self.bbr.clone_box(), past: self.past.clone(), ..*self })
    }

    fn initial_window(&self) -> u64 {
        self.bbr.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control() -> (Control, Instant) {
        let now = Instant::now();
        let built = Arc::new(Steady).build(now, 1200);
        (*built.into_any().downcast::<Control>().unwrap(), now)
    }

    /// Un segundo en el que llegan `rate` bytes, con esa ida y vuelta, y se pierden `lost`.
    fn second(control: &mut Control, now: &mut Instant, rate: u64, rtt: u64, lost: u64) {
        control.rtt = Duration::from_millis(rtt);
        for _ in 0..4 {
            *now += SLICE;
            (control.arrived, control.lost, control.shortest) = (rate / 4, lost / 4, control.rtt);
            control.close_slice(*now);
        }
    }

    #[test]
    fn a_longer_path_keeps_the_speed() {
        let (mut control, mut now) = control();
        second(&mut control, &mut now, 4_000_000, 40, 0);
        assert!(control.rate > 5_000_000, "con lugar para subir");
        second(&mut control, &mut now, 4_000_000, 240, 0);
        assert!(control.rate > 3_700_000);
        assert!(control.window() > 900_000, "lo que hay en camino con 240 ms");
        for _ in 0..10 {
            second(&mut control, &mut now, 4_000_000, 240, 0);
        }
        assert!(control.rate > 5_000_000, "ya es lo normal");
    }

    #[test]
    fn it_gives_way_when_the_link_shrinks() {
        let (mut control, mut now) = control();
        second(&mut control, &mut now, 1_250_000, 40, 0);
        second(&mut control, &mut now, 500_000, 200, 0);
        assert!(control.rate < 500_000, "con cola no empuja más de lo que llega");
        second(&mut control, &mut now, 500_000, 40, 50_000);
        assert!(control.rate < 400_000, "con pérdidas, menos");
    }
}
