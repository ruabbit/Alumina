use std::{
    cell::Cell,
    time::{Duration, Instant, SystemTime},
};

pub struct GuestClock {
    pub origin: Instant,
    epoch: Cell<SystemTime>,
    elapsed: Cell<Duration>,
    busy: Cell<Duration>,
    pub interactive: Cell<bool>,
}
impl Default for GuestClock {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            epoch: Cell::new(SystemTime::now()),
            elapsed: Default::default(),
            busy: Default::default(),
            interactive: Default::default(),
        }
    }
}
impl GuestClock {
    pub fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }
    pub fn now(&self) -> Instant {
        self.origin + self.elapsed()
    }
    pub fn calendar(&self) -> SystemTime {
        self.epoch.get() + self.elapsed()
    }
    pub fn set_calendar(&self, timestamp: SystemTime) {
        self.epoch.set(timestamp - self.elapsed());
    }
    pub fn advance(&self, duration: Duration) {
        self.elapsed.set(self.elapsed() + duration);
    }
    pub fn ran(&self, instructions: u64, active: Duration) -> Duration {
        // Translation pauses on a cold host must not consume the guest's wake and input deadlines.
        let duration = if self.interactive.get() {
            active.min(Duration::from_nanos(instructions.saturating_mul(40)))
        } else {
            Duration::from_nanos(instructions.saturating_mul(10))
        };
        self.busy.set(self.busy.get() + duration);
        self.advance(duration);
        duration
    }
    pub fn cpu_load(&self) -> [u32; 4] {
        // XNU reports aggregate 100 Hz ticks. Two advertised processors share
        // one runnable virtual CPU, while the other processor remains idle.
        let active = self.busy.get().as_nanos();
        let idle = 2 * self.elapsed().as_nanos() - active;
        [(active / 10_000_000) as u32, 0, (idle / 10_000_000) as u32, 0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translation_and_idle_advance_monotonic_and_calendar_together() {
        let clock = GuestClock::default();
        let wall = clock.calendar();
        clock.ran(10_000, Duration::from_secs(2));
        assert_eq!(clock.elapsed(), Duration::from_micros(100));
        clock.interactive.set(true);
        clock.ran(10_000, Duration::from_secs(2));
        clock.ran(20_000, Duration::from_micros(100));
        clock.advance(Duration::from_secs(1));
        let elapsed = Duration::from_secs(1) + Duration::from_micros(600);
        assert_eq!(clock.now() - clock.origin, elapsed);
        assert_eq!(clock.calendar().duration_since(wall).unwrap(), elapsed);
    }
}
