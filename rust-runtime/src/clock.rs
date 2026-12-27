use std::{
    cell::Cell,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime},
};

// Boot instruction pacing: 2 ns/instr (500 MIPS), matching the iPhone 4s A5
// (dual-core Cortex-A9 @ 800 MHz) instruction rate closely enough that boot
// deadlines match hardware timing across all builds.
const DEFAULT_BOOT_NS_PER_INSTR: u64 = 2;
const MIN_BOOT_NS_PER_INSTR: u64 = 1;
const MAX_BOOT_NS_PER_INSTR: u64 = 100;
/// Maximum wall-clock duration of an interactive render burst whose non-stall
/// host time (GL/GPU, syscalls, idle polling) is reconciled into the guest
/// clock on idle entry so 60 Hz vblank pacing tracks 1.0x real time without
/// ever advancing guest time across heavy boot/load bursts.
const MAX_FRAME_RECONCILE_WALL: Duration = Duration::from_millis(60);

fn parse_boot_ns_per_instr(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&ns| (MIN_BOOT_NS_PER_INSTR..=MAX_BOOT_NS_PER_INSTR).contains(&ns))
        .unwrap_or(DEFAULT_BOOT_NS_PER_INSTR)
}

fn boot_ns_per_instr() -> u64 {
    static VALUE: OnceLock<u64> = OnceLock::new();
    *VALUE.get_or_init(|| {
        let raw = std::env::var("ALUMINA_BOOT_NS_PER_INSTR").ok();
        parse_boot_ns_per_instr(raw.as_deref())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InteractiveClockMode {
    /// Segmented clock (default): execution slices advance by instruction pacing
    /// (capped by real slice wall time so fast tight loops never outrun real time),
    /// and all-tasks-idle sleeps advance by actual slept wall time (clamped).
    Segmented,
    /// Legacy real-time wall-clock sync (`ALUMINA_INTERACTIVE_CLOCK=wall`).
    Wall,
}

fn parse_interactive_clock_mode(raw: Option<&str>) -> InteractiveClockMode {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("wall") => InteractiveClockMode::Wall,
        _ => InteractiveClockMode::Segmented,
    }
}

fn interactive_clock_mode() -> InteractiveClockMode {
    static MODE: OnceLock<InteractiveClockMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("ALUMINA_INTERACTIVE_CLOCK").ok();
        parse_interactive_clock_mode(raw.as_deref())
    })
}

pub struct GuestClock {
    pub origin: Instant,
    epoch: Cell<SystemTime>,
    elapsed: Cell<Duration>,
    busy: Cell<Duration>,
    pub interactive: Cell<bool>,
    // (last sync wall time, cumulative translation stall at that time); used only in Wall mode.
    anchor: Cell<Option<(Instant, Duration)>>,
    // (last idle wall time, cumulative stall, guest elapsed) for bounded 60 Hz frame reconciliation.
    frame_anchor: Cell<Option<(Instant, Duration, Duration)>>,
    boot_ns_per_instr: u64,
    interactive_mode: InteractiveClockMode,
}
impl Default for GuestClock {
    fn default() -> Self {
        Self::with_mode(boot_ns_per_instr(), interactive_clock_mode())
    }
}
impl GuestClock {
    fn with_boot_ns_per_instr(ns: u64) -> Self {
        Self::with_mode(ns, InteractiveClockMode::Segmented)
    }
    fn with_mode(ns: u64, interactive_mode: InteractiveClockMode) -> Self {
        Self {
            origin: Instant::now(),
            epoch: Cell::new(SystemTime::now()),
            elapsed: Default::default(),
            busy: Default::default(),
            interactive: Default::default(),
            anchor: Default::default(),
            frame_anchor: Default::default(),
            boot_ns_per_instr: ns.clamp(MIN_BOOT_NS_PER_INSTR, MAX_BOOT_NS_PER_INSTR),
            interactive_mode,
        }
    }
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
        if self.interactive.get() {
            match self.interactive_mode {
                InteractiveClockMode::Wall => {
                    // Legacy real-time mode: the guest clock follows the host wall
                    // clock and is advanced by `sync`, not by instruction counts.
                    // Only CPU load accounting uses the slice here.
                    let duration = active.min(Duration::from_nanos(instructions.saturating_mul(40)));
                    self.busy.set(self.busy.get() + duration);
                    return Duration::ZERO;
                }
                InteractiveClockMode::Segmented => {
                    // Execution segment: advance by instruction pacing (default
                    // 2 ns/instr = 500 MIPS), capped by actual slice wall time so
                    // fast host JIT loops never outrun real time (animations/timers).
                    let duration = Duration::from_nanos(
                        instructions.saturating_mul(self.boot_ns_per_instr),
                    )
                    .min(active);
                    self.busy.set(self.busy.get() + duration);
                    self.advance(duration);
                    return duration;
                }
            }
        }
        // Boot: deterministic instruction-based time, so cold translation on
        // a slow host does not consume launchd and watchdog deadlines.
        let duration = Duration::from_nanos(instructions.saturating_mul(self.boot_ns_per_instr));
        self.busy.set(self.busy.get() + duration);
        self.advance(duration);
        duration
    }
    /// All-tasks-idle sleep step: advances guest time by the actual slept wall
    /// duration clamped to `max` (prevents timer storms after host suspend).
    /// In legacy interactive `Wall` mode this is a no-op because `sync` owns
    /// wall-clock advancement.
    pub fn idle(&self, slept: Duration, max: Duration) -> Duration {
        if self.interactive.get() && self.interactive_mode == InteractiveClockMode::Wall {
            return Duration::ZERO;
        }
        let step = slept.min(max);
        self.advance(step);
        step
    }
    /// In interactive `Segmented` mode, reconcile bounded non-stall wall time
    /// (GL draws, syscalls, idle polling) from a fast frame (<= 60 ms) when all
    /// tasks enter idle so 60 Hz vblank delivery tracks 1.0x real time without
    /// ever backfilling slow bursts (> 60 ms) or JIT translation stalls.
    pub fn reconcile_interactive_frame(&self, now: Instant, stall: Duration) -> Duration {
        if !self.interactive.get() || self.interactive_mode != InteractiveClockMode::Segmented {
            return Duration::ZERO;
        }
        let guest_now = self.elapsed();
        let mut added = Duration::ZERO;
        if let Some((prev_wall, prev_stall, prev_guest)) = self.frame_anchor.get() {
            let wall_dt = now
                .saturating_duration_since(prev_wall)
                .saturating_sub(stall.saturating_sub(prev_stall));
            if wall_dt <= MAX_FRAME_RECONCILE_WALL {
                let guest_dt = guest_now.saturating_sub(prev_guest);
                let gap = wall_dt.saturating_sub(guest_dt);
                if !gap.is_zero() {
                    self.advance(gap);
                    added = gap;
                }
            }
        }
        self.frame_anchor.set(Some((now, stall, self.elapsed())));
        added
    }
    pub fn mark_frame_anchor(&self, now: Instant, stall: Duration) {
        if self.interactive.get() && self.interactive_mode == InteractiveClockMode::Segmented {
            self.frame_anchor.set(Some((now, stall, self.elapsed())));
        }
    }
    /// Legacy real-time interactive clock (`ALUMINA_INTERACTIVE_CLOCK=wall`):
    /// guest time = host wall time minus translation stalls. In the default
    /// `Segmented` mode this is a no-op so idle transitions never backfill
    /// wall-clock emulation overhead from prior execution segments.
    pub fn sync(&self, now: Instant, stall: Duration, max: Duration) -> Duration {
        if !self.interactive.get() || self.interactive_mode != InteractiveClockMode::Wall {
            return Duration::ZERO;
        }
        let elapsed = self.elapsed();
        let Some((wall, stalled)) = self.anchor.get() else {
            self.anchor.set(Some((now, stall)));
            return Duration::ZERO;
        };
        let step = now
            .saturating_duration_since(wall)
            .saturating_sub(stall.saturating_sub(stalled))
            .min(max);
        self.anchor.set(Some((now, stall)));
        let _ = elapsed;
        self.advance(step);
        step
    }
    pub fn cpu_load(&self) -> [u32; 4] {
        // XNU reports aggregate 100 Hz ticks. Two advertised processors share
        // one runnable virtual CPU, while the other processor remains idle.
        let active = self.busy.get().as_nanos();
        let idle = self
            .elapsed()
            .as_nanos()
            .saturating_mul(2)
            .saturating_sub(active);
        [(active / 10_000_000) as u32, 0, (idle / 10_000_000) as u32, 0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn translation_and_idle_advance_monotonic_and_calendar_together() {
        let clock = GuestClock::with_boot_ns_per_instr(DEFAULT_BOOT_NS_PER_INSTR);
        let wall = clock.calendar();
        clock.ran(10_000, Duration::from_secs(2));
        assert_eq!(clock.elapsed(), Duration::from_micros(20));
        clock.interactive.set(true);
        // Segmented interactive mode advances by instruction pacing capped by slice wall.
        assert_eq!(clock.ran(10_000, Duration::from_secs(2)), Duration::from_micros(20));
        assert_eq!(clock.ran(20_000, Duration::from_micros(100)), Duration::from_micros(40));
        clock.advance(Duration::from_secs(1));
        let elapsed = Duration::from_secs(1) + Duration::from_micros(80);
        assert_eq!(clock.now() - clock.origin, elapsed);
        assert_eq!(clock.calendar().duration_since(wall).unwrap(), elapsed);
    }
    #[test]
    fn boot_clock_override_parses_valid_bounds_and_falls_back_to_default() {
        assert_eq!(parse_boot_ns_per_instr(None), 2);
        assert_eq!(parse_boot_ns_per_instr(Some("1")), 1);
        assert_eq!(parse_boot_ns_per_instr(Some(" 10 ")), 10);
        assert_eq!(parse_boot_ns_per_instr(Some("100")), 100);
        // Out-of-range, zero, negative, empty or non-numeric values fall back safely.
        for bad in ["", " ", "0", "-2", "101", "999999999999999999999", "abc"] {
            assert_eq!(parse_boot_ns_per_instr(Some(bad)), 2, "bad={bad:?}");
        }
        let default_clock = GuestClock::with_boot_ns_per_instr(parse_boot_ns_per_instr(None));
        assert_eq!(default_clock.ran(10_000, Duration::from_secs(1)), Duration::from_micros(20));
        assert_eq!(default_clock.elapsed(), Duration::from_micros(20));
        let override_clock = GuestClock::with_boot_ns_per_instr(parse_boot_ns_per_instr(Some("10")));
        assert_eq!(override_clock.ran(10_000, Duration::from_secs(1)), Duration::from_micros(100));
        assert_eq!(override_clock.elapsed(), Duration::from_micros(100));
    }
    #[test]
    fn interactive_clock_mode_parses_wall_and_defaults_to_segmented() {
        assert_eq!(parse_interactive_clock_mode(None), InteractiveClockMode::Segmented);
        assert_eq!(parse_interactive_clock_mode(Some("")), InteractiveClockMode::Segmented);
        assert_eq!(parse_interactive_clock_mode(Some("segmented")), InteractiveClockMode::Segmented);
        assert_eq!(parse_interactive_clock_mode(Some("unknown")), InteractiveClockMode::Segmented);
        assert_eq!(parse_interactive_clock_mode(Some("wall")), InteractiveClockMode::Wall);
        assert_eq!(parse_interactive_clock_mode(Some(" WALL ")), InteractiveClockMode::Wall);
    }
    #[test]
    fn interactive_segmented_execution_uses_instructions_capped_by_slice_wall() {
        let clock = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Segmented);
        clock.interactive.set(true);
        // Slow emulation (50 MIPS): 10_000 instrs taking 200 us advances only 20 us.
        assert_eq!(clock.ran(10_000, Duration::from_micros(200)), Duration::from_micros(20));
        // Fast tight JIT loop (2000 MIPS > 500 MIPS): capped at slice_wall (500 us) so timers/animations never outrun real time.
        assert_eq!(clock.ran(1_000_000, Duration::from_micros(500)), Duration::from_micros(500));
        // Empty slice (0 instructions): advances nothing even if host spent wall time polling.
        assert_eq!(clock.ran(0, Duration::from_millis(5)), Duration::ZERO);
        assert_eq!(clock.elapsed(), Duration::from_micros(520));
    }
    #[test]
    fn interactive_segmented_idle_clamps_and_never_backfills_execution_wall() {
        let clock = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Segmented);
        let t0 = Instant::now();
        let max = Duration::from_millis(250);
        clock.interactive.set(true);
        // Slow execution segment: 10_000 instrs take 5 seconds of host wall time -> only 20 us guest time.
        assert_eq!(clock.ran(10_000, Duration::from_secs(5)), Duration::from_micros(20));
        // sync() is a no-op in segmented mode and never backfills the 5 s wall-clock gap.
        assert_eq!(clock.sync(t0, Duration::ZERO, max), Duration::ZERO);
        assert_eq!(clock.sync(t0 + Duration::from_secs(5), Duration::ZERO, max), Duration::ZERO);
        // Transition to idle advances only by actual slept duration.
        assert_eq!(clock.idle(Duration::from_millis(2), max), Duration::from_millis(2));
        assert_eq!(clock.elapsed(), Duration::from_millis(2) + Duration::from_micros(20));
        // Host sleep during idle is clamped at 250 ms.
        assert_eq!(clock.idle(Duration::from_secs(60), max), max);
        assert_eq!(clock.elapsed(), Duration::from_millis(252) + Duration::from_micros(20));
    }
    #[test]
    fn cpu_load_tracks_mixed_busy_and_idle_without_underflow() {
        let clock = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Segmented);
        clock.interactive.set(true);
        // 100 ms busy (50M instrs @ 2 ns/instr, taking 200 ms wall) -> 10 ticks active, 10 ticks idle (2nd vCPU).
        assert_eq!(clock.ran(50_000_000, Duration::from_millis(200)), Duration::from_millis(100));
        assert_eq!(clock.cpu_load(), [10, 0, 10, 0]);
        // 100 ms all-idle -> 10 ticks active, 30 ticks idle (both vCPUs idle during the 100 ms).
        assert_eq!(clock.idle(Duration::from_millis(100), Duration::from_millis(250)), Duration::from_millis(100));
        assert_eq!(clock.cpu_load(), [10, 0, 30, 0]);

        // Legacy Wall mode: even if busy exceeds 2 * elapsed, cpu_load saturates instead of panicking.
        let wall = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Wall);
        wall.interactive.set(true);
        wall.ran(10_000_000, Duration::from_millis(500));
        assert_eq!(wall.cpu_load(), [40, 0, 0, 0]);
    }
    #[test]
    fn interactive_wall_mode_tracks_wall_time_minus_translation_stalls() {
        let clock = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Wall);
        let t0 = Instant::now();
        let max = Duration::from_millis(250);
        // Boot: nothing advances from wall time.
        assert_eq!(clock.sync(t0, Duration::ZERO, max), Duration::ZERO);
        clock.interactive.set(true);
        assert_eq!(clock.sync(t0, Duration::ZERO, max), Duration::ZERO);
        // Running slices and idle sleeps leave time to the real-time sync.
        assert_eq!(clock.ran(1_000_000, Duration::from_millis(5)), Duration::ZERO);
        assert_eq!(clock.idle(Duration::from_millis(2), max), Duration::ZERO);
        let before = clock.elapsed();
        // 16 ms of wall time, 3 ms of it translating: guest advances 13 ms.
        assert_eq!(clock.sync(t0 + Duration::from_millis(16), Duration::from_millis(3), max), Duration::from_millis(13));
        assert_eq!(clock.elapsed() - before, Duration::from_millis(13));
        // A host suspension is clamped.
        assert_eq!(clock.sync(t0 + Duration::from_secs(60), Duration::from_millis(3), max), max);
        // Time never goes backwards.
        assert_eq!(clock.sync(t0 + Duration::from_secs(60), Duration::from_millis(3), max), Duration::ZERO);
    }
    #[test]
    fn interactive_segmented_reconciles_fast_frame_without_backfilling_slow_bursts() {
        let clock = GuestClock::with_mode(DEFAULT_BOOT_NS_PER_INSTR, InteractiveClockMode::Segmented);
        let t0 = Instant::now();
        clock.interactive.set(true);
        // First anchor at idle entry.
        assert_eq!(clock.reconcile_interactive_frame(t0, Duration::ZERO), Duration::ZERO);
        // Fast 8.4 ms render frame (200k instrs -> 0.4 ms guest time, 0 stall): reconciles the 8.0 ms GPU/host gap.
        clock.ran(200_000, Duration::from_micros(8_400));
        let added = clock.reconcile_interactive_frame(t0 + Duration::from_micros(8_400), Duration::ZERO);
        assert_eq!(added, Duration::from_micros(8_000));
        assert_eq!(clock.elapsed(), Duration::from_micros(8_400));
        // Slow 120 ms boot/load burst (> 33 ms): never backfilled, stays purely instruction-paced.
        let before_slow = clock.elapsed();
        clock.ran(1_000_000, Duration::from_millis(120));
        let slow_added = clock.reconcile_interactive_frame(t0 + Duration::from_millis(130), Duration::ZERO);
        assert_eq!(slow_added, Duration::ZERO);
        assert_eq!(clock.elapsed() - before_slow, Duration::from_millis(2));
        // Translation stall is excluded from reconciliation.
        let t1 = t0 + Duration::from_millis(130);
        let before_stall = clock.elapsed();
        clock.ran(100_000, Duration::from_millis(10));
        let stall_added = clock.reconcile_interactive_frame(t1 + Duration::from_millis(10), Duration::from_millis(6));
        assert_eq!(stall_added, Duration::from_micros(3_800));
        assert_eq!(clock.elapsed() - before_stall, Duration::from_millis(4));
    }
}
