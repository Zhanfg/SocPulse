//! Read-only policy recommendations with fast release and delayed restriction.
//! Percentages are research defaults, not validated energy-optimal values.
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Workload { Idle, CpuBound, GpuBound, Mixed, Uncertain, Moderate }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Thermal { Unknown, Normal, Limited }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Advice {
    pub workload: Workload,
    /// None means defer to the system; it never means force a higher frequency.
    pub cpu_percent: Option<u8>,
    pub gpu_percent: Option<u8>,
}

fn valid(value: Option<u16>) -> Option<u16> { value.filter(|v| *v <= 10_000) }

fn classify(cpu: Option<u16>, gpu: Option<u16>) -> Workload {
    match (valid(cpu), valid(gpu)) {
        (Some(c), Some(g)) if c <= 500 && g <= 500 => Workload::Idle,
        (Some(c), Some(g)) if c >= 7500 && g >= 7500 => Workload::Mixed,
        (Some(c), Some(g)) if c >= 7500 && g < 7500 => Workload::CpuBound,
        (Some(c), Some(g)) if c < 7500 && g >= 7500 => Workload::GpuBound,
        (Some(_), Some(_)) => Workload::Moderate,
        _ => Workload::Uncertain,
    }
}

#[derive(Default)]
struct Lane {
    current: Option<u8>,
    pending: Option<(u8, Duration)>,
}
impl Lane {
    fn update(&mut self, target: Option<u8>, now: Duration) -> Option<u8> {
        let Some(target) = target else {
            self.current = None;
            self.pending = None;
            return None;
        };
        let current = self.current.unwrap_or(100);
        if target >= current {
            self.pending = None;
            self.current = Some(target);
        } else {
            match self.pending {
                Some((p, since)) if p == target && now >= since => {
                    if now - since >= Duration::from_secs(3) {
                        self.current = Some(target);
                        self.pending = None;
                    }
                }
                _ => self.pending = Some((target, now)),
            }
        }
        self.current.filter(|p| *p < 100)
    }
}

#[derive(Default)]
pub struct Advisor { cpu: Lane, gpu: Lane, last: Option<Duration> }

impl Advisor {
    /// Monotonic time from the caller. Missing thermal telemetry or thermal
    /// pressure defers both lanes to vendor policy. Interactive demand also
    /// releases restrictions immediately (does not command a frequency boost).
    pub fn update(&mut self, cpu: Option<u16>, gpu: Option<u16>, thermal: Thermal, interactive: bool, now: Duration) -> Advice {
        let workload = classify(cpu, gpu);
        if self.last.is_some_and(|last| now < last) {
            *self = Self::default();
            return Advice { workload, cpu_percent: None, gpu_percent: None };
        }
        self.last = Some(now);
        let target = |load| {
            if thermal != Thermal::Normal || interactive { return None; }
            match valid(load) {
                Some(0..=500) => Some(65),
                Some(501..=4000) => Some(85),
                Some(_) => Some(100),
                None => None,
            }
        };
        Advice {
            workload,
            cpu_percent: self.cpu.update(target(cpu), now),
            gpu_percent: self.gpu.update(target(gpu), now),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sec(s: u64) -> Duration { Duration::from_secs(s) }
    #[test] fn idle_requires_dwell_and_demand_releases() {
        let mut a = Advisor::default();
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, false, sec(0)).cpu_percent, None);
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, false, sec(2)).cpu_percent, None);
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, false, sec(3)).cpu_percent, Some(65));
        let x = a.update(Some(9000), Some(0), Thermal::Normal, false, sec(4));
        assert_eq!(x.workload, Workload::CpuBound);
        assert_eq!(x.cpu_percent, None);
        assert_eq!(x.gpu_percent, Some(65));
    }
    #[test] fn unknown_and_thermal_pressure_defer() {
        let mut a = Advisor::default();
        a.update(Some(0), Some(0), Thermal::Normal, false, sec(0));
        let x = a.update(Some(0), Some(0), Thermal::Normal, false, sec(3));
        assert_eq!(x.gpu_percent, Some(65));
        let x = a.update(Some(0), Some(0), Thermal::Limited, false, sec(4));
        assert_eq!((x.cpu_percent, x.gpu_percent), (None, None));
        let x = a.update(Some(0), None, Thermal::Unknown, false, sec(8));
        assert_eq!((x.cpu_percent, x.gpu_percent), (None, None));
    }
    #[test] fn interactive_and_time_regression_reset() {
        let mut a = Advisor::default();
        a.update(Some(0), Some(0), Thermal::Normal, false, sec(10));
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, false, sec(13)).cpu_percent, Some(65));
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, true, sec(14)).cpu_percent, None);
        assert_eq!(a.update(Some(0), Some(0), Thermal::Normal, false, sec(1)).cpu_percent, None);
    }
    #[test] fn malformed_utilization_is_unknown() {
        let mut a = Advisor::default();
        assert_eq!(a.update(Some(10_001), Some(0), Thermal::Normal, false, sec(0)).workload, Workload::Uncertain);
    }
}
