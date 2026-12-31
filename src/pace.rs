//! Un tope de ritmo para lo que piden otros: deja pasar una ráfaga y después lo demás de a poco.

use std::time::{Duration, Instant};

pub struct Pace {
    most: f32,
    per_second: f32,
    left: f32,
    at: Instant,
}

impl Pace {
    pub fn new(most: u32, per_second: f32) -> Self {
        Self { most: most as f32, per_second, left: most as f32, at: Instant::now() }
    }

    /// `false` si ya se pidió demasiado.
    pub fn take(&mut self) -> bool {
        let now = Instant::now();
        self.left = (self.left + (now - self.at).as_secs_f32() * self.per_second).min(self.most);
        self.at = now;
        let enough = self.left >= 1.0;
        if enough {
            self.left -= 1.0;
        }
        enough
    }

    /// Espera su turno. Mientras tanto no se lee nada más, y eso frena a quien manda de más.
    pub async fn wait(&mut self) {
        while !self.take() {
            tokio::time::sleep(Duration::from_secs_f32((1.0 - self.left) / self.per_second)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_burst_passes_and_the_rest_waits() {
        let mut pace = Pace::new(3, 20.0);
        assert_eq!([(); 5].map(|()| pace.take()), [true, true, true, false, false]);
        let started = Instant::now();
        for _ in 0..4 {
            pace.wait().await;
        }
        assert!(started.elapsed() >= Duration::from_millis(150), "{:?}", started.elapsed());
    }
}
