//! Independent CPU observation and conservative, read-only cap planning.
use std::fs;
use std::io;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub id: u32,
    pub hardware_min: u64,
    pub hardware_max: u64,
    pub current_min: u64,
    pub current_max: u64,
    pub frequencies: Vec<u64>,
}

fn integer(path: &Path) -> io::Result<u64> {
    fs::read_to_string(path)?.trim().parse().map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, "invalid frequency")
    })
}

/// A malformed policy aborts discovery; absent OPP tables are not guessed.
pub fn discover(root: &Path) -> io::Result<Vec<Policy>> {
    let mut policies = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix("policy"))
            .and_then(|s| s.parse::<u32>().ok()) else { continue; };
        let p = entry.path();
        let hardware_min = integer(&p.join("cpuinfo_min_freq"))?;
        let hardware_max = integer(&p.join("cpuinfo_max_freq"))?;
        let current_min = integer(&p.join("scaling_min_freq"))?;
        let current_max = integer(&p.join("scaling_max_freq"))?;
        if hardware_min == 0 || hardware_min > current_min || current_min > current_max
            || current_max > hardware_max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "inconsistent policy limits"));
        }
        let mut frequencies = match fs::read_to_string(p.join("scaling_available_frequencies")) {
            Ok(s) => s.split_whitespace().map(str::parse::<u64>).collect::<Result<Vec<_>, _>>()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid OPP table"))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        frequencies.retain(|f| *f >= hardware_min && *f <= hardware_max);
        frequencies.sort_unstable();
        frequencies.dedup();
        policies.push(Policy { id, hardware_min, hardware_max, current_min, current_max, frequencies });
    }
    policies.sort_unstable_by_key(|p| p.id);
    if policies.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no cpufreq policies"));
    }
    Ok(policies)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    Cap(u64),
    Unchanged,
    NoSafeOpp,
    InvalidPercent,
}

/// Never exceed the current vendor cap, never lower the current minimum, and
/// never fabricate a supported OPP. Percent is relative to hardware maximum.
pub fn plan(policy: &Policy, percent: u8) -> Plan {
    if !(1..=100).contains(&percent) { return Plan::InvalidPercent; }
    let requested = ((policy.hardware_max as u128 * percent as u128) / 100) as u64;
    let ceiling = requested.min(policy.current_max);
    if ceiling == policy.current_max { return Plan::Unchanged; }
    match policy.frequencies.iter().copied()
        .filter(|f| *f >= policy.current_min && *f <= ceiling).max() {
        Some(f) => Plan::Cap(f),
        None => Plan::NoSafeOpp,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTicks { pub total: u64, pub idle: u64 }

/// Linux /proc/stat aggregate: guest counters are already included in user/nice.
pub fn parse_cpu_stat(text: &str) -> Option<CpuTicks> {
    let line = text.lines().find(|line| line.split_whitespace().next() == Some("cpu"))?;
    let mut fields = line.split_whitespace();
    fields.next()?;
    let mut ticks = [0u64; 8];
    let mut count = 0;
    for (i, v) in fields.take(8).enumerate() {
        ticks[i] = v.parse().ok()?;
        count += 1;
    }
    if count < 4 { return None; }
    let total = ticks.iter().try_fold(0u64, |sum, x| sum.checked_add(*x))?;
    let idle = ticks[3].checked_add(ticks[4])?;
    Some(CpuTicks { total, idle })
}

/// Counter resets, impossible idle deltas, and zero elapsed ticks are unknown.
pub fn utilization_bps(before: CpuTicks, after: CpuTicks) -> Option<u16> {
    let total = after.total.checked_sub(before.total)?;
    let idle = after.idle.checked_sub(before.idle)?;
    let busy = total.checked_sub(idle)?;
    if total == 0 { return None; }
    Some(((busy as u128 * 10_000) / total as u128) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn p() -> Policy {
        Policy { id: 0, hardware_min: 300, hardware_max: 2000, current_min: 500,
            current_max: 1500, frequencies: vec![300, 500, 800, 1200, 1500, 2000] }
    }
    #[test] fn cap_rounds_down() { assert_eq!(plan(&p(), 55), Plan::Cap(800)); }
    #[test] fn respects_vendor_cap() { assert_eq!(plan(&p(), 100), Plan::Unchanged); }
    #[test] fn respects_min() { assert_eq!(plan(&p(), 20), Plan::NoSafeOpp); }
    #[test] fn invalid_percent() { assert_eq!(plan(&p(), 0), Plan::InvalidPercent); }
    #[test] fn absent_opps() { let mut p = p(); p.frequencies.clear(); assert_eq!(plan(&p, 60), Plan::NoSafeOpp); }
    #[test] fn guest_not_double_counted() { assert_eq!(parse_cpu_stat("cpu 10 20 30 40 5 1 2 3 99 99"), Some(CpuTicks { total: 111, idle: 45 })); }
    #[test] fn utilization() { assert_eq!(utilization_bps(CpuTicks {total: 100, idle: 50}, CpuTicks {total: 200, idle: 75}), Some(7500)); }
    #[test] fn reset() { assert_eq!(utilization_bps(CpuTicks {total: 100, idle: 50}, CpuTicks {total: 90, idle: 40}), None); }
    #[test] fn zero_delta() { let t = CpuTicks {total: 100, idle: 50}; assert_eq!(utilization_bps(t, t), None); }
    #[test] fn malformed() { assert_eq!(parse_cpu_stat("cpu 1 x 3 4"), None); }
    #[test] fn overflow() { assert_eq!(parse_cpu_stat("cpu 18446744073709551615 1 0 0"), None); }
    #[test] fn idle_exceeds_total_delta() { assert_eq!(utilization_bps(CpuTicks {total: 100, idle: 20}, CpuTicks {total: 110, idle: 40}), None); }
}

/// Transaction protocol for fixture backends.
pub mod transaction;

#[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub mod runtime;

pub mod telemetry;
pub mod policy;
