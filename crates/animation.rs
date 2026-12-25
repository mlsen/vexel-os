use std::time::{Duration, Instant};

/// Wayland may wake poll immediately when the compositor releases a buffer.
/// Such a wakeup is not a request for another full-screen animation frame.
#[derive(Default)]
pub struct AnimationTimer {
    next: Option<Instant>,
}

impl AnimationTimer {
    pub fn tick(&mut self, now: Instant, period: Option<Duration>) -> bool {
        let Some(period) = period else {
            self.next = None;
            return false;
        };
        if self.next.is_some_and(|next| next > now) {
            return false;
        }
        // A slow frame should never cause a burst of catch-up renders.
        self.next = Some(now + period);
        true
    }

    pub fn poll_timeout_ms(&self, now: Instant, idle_ms: i32) -> i32 {
        let Some(next) = self.next else {
            return idle_ms;
        };
        let ms = next
            .saturating_duration_since(now)
            .as_nanos()
            .div_ceil(1_000_000);
        ms.clamp(1, idle_ms as u128) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_wakeups_do_not_advance_the_animation() {
        let mut timer = AnimationTimer::default();
        let start = Instant::now();
        let period = Some(Duration::from_millis(32));
        let frames = (0..1000)
            .filter(|&ms| timer.tick(start + Duration::from_millis(ms), period))
            .count();
        assert_eq!(frames, 32);
        let late = start + Duration::from_secs(3);
        assert!(timer.tick(late, period));
        assert_eq!(
            timer.poll_timeout_ms(late + Duration::from_micros(1100), 250),
            31
        );
        assert!(!timer.tick(late, None));
        assert_eq!(timer.poll_timeout_ms(late, 250), 250);
        assert!(timer.tick(late, period));
    }
}
