//! CPU accounting at dispatch, trap, return to user and deschedule boundaries.
//! Only the running hart changes the phase, under the task's scheduler lock.
//! Keep native ticks until ABI conversion so rounding cannot accumulate per trap.

use core::ops::{Add, AddAssign};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CpuUsage {
    pub(crate) user: u64,
    pub(crate) system: u64,
}

impl AddAssign for CpuUsage {
    fn add_assign(&mut self, rhs: Self) {
        self.user = self.user.saturating_add(rhs.user);
        self.system = self.system.saturating_add(rhs.system);
    }
}

impl Add for CpuUsage {
    type Output = Self;

    fn add(mut self, rhs: Self) -> Self {
        self += rhs;
        self
    }
}

pub(crate) fn scale_ticks(ticks: u64, frequency: u64, units_per_second: u64) -> u64 {
    ((u128::from(ticks) * u128::from(units_per_second)) / u128::from(frequency))
        .min(u128::from(u64::MAX)) as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    User,
    System,
}

#[derive(Default)]
pub(crate) struct TaskCpuUsage {
    total: CpuUsage,
    running: Option<(Mode, u64)>,
}

impl TaskCpuUsage {
    pub(crate) fn dispatch(&mut self, now: u64) {
        debug_assert!(self.running.is_none(), "already accounting for a running task");
        self.running = Some((Mode::System, now));
    }

    pub(crate) fn trap(&mut self, now: u64) {
        debug_assert!(matches!(self.running, Some((Mode::User, _))));
        self.total = self.snapshot(now);
        self.running = Some((Mode::System, now));
    }

    pub(crate) fn return_to_user(&mut self, now: u64) {
        debug_assert!(matches!(self.running, Some((Mode::System, _))));
        self.total = self.snapshot(now);
        self.running = Some((Mode::User, now));
    }

    pub(crate) fn deschedule(&mut self, now: u64) {
        debug_assert!(matches!(self.running, Some((Mode::System, _))));
        self.total = self.snapshot(now);
        self.running = None;
    }

    pub(crate) fn off_cpu_total(&self) -> CpuUsage {
        debug_assert!(self.running.is_none());
        self.total
    }

    pub(crate) fn snapshot(&self, now: u64) -> CpuUsage {
        let mut usage = self.total;
        if let Some((mode, start)) = self.running {
            let dst = match mode {
                Mode::User => &mut usage.user,
                Mode::System => &mut usage.system,
            };
            *dst = dst.saturating_add(now.saturating_sub(start));
        }
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_trap_phases_but_not_time_off_cpu() {
        let mut task = TaskCpuUsage::default();
        task.dispatch(10);
        task.return_to_user(11);
        task.trap(32);
        task.deschedule(35);
        assert_eq!(task.off_cpu_total(), CpuUsage { user: 21, system: 4 });
        assert_eq!(task.snapshot(100), task.off_cpu_total());
        // Resume on a hart with a different dispatch timestamp; no remote
        // interval or idle time may be carried across the switch.
        task.dispatch(80);
        assert_eq!(task.snapshot(83), CpuUsage { user: 21, system: 7 });
        task.return_to_user(85);
        assert_eq!(task.snapshot(95), CpuUsage { user: 31, system: 9 });
        task.trap(95);
        assert_eq!(task.snapshot(97), CpuUsage { user: 31, system: 11 });
    }

    #[test]
    fn totals_and_tick_conversion_saturate_and_do_not_round_early() {
        let usage = CpuUsage { user: u64::MAX, system: 7 } + CpuUsage { user: 1, system: 5 };
        assert_eq!(usage, CpuUsage { user: u64::MAX, system: 12 });
        assert_eq!(scale_ticks(usage.user, 1, 1_000_000), u64::MAX);
        assert_eq!(scale_ticks(usage.system, 10_000_000, 1_000_000), 1);
        assert_eq!(scale_ticks(15_125_000, 12_500_000, 1_000_000), 1_210_000);
    }
}
