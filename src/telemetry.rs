//! Read-only topology and device telemetry. Missing samples remain unknown.
use crate::{parse_cpu_stat, CpuTicks};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Accept Linux CPU lists in comma/range or whitespace-separated form.
pub fn parse_cpu_list(text: &str) -> io::Result<Vec<u32>> {
    let mut cpus = BTreeSet::new();
    for token in text.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|s| !s.is_empty()) {
        let parse = |s: &str| s.parse::<u32>().ok().filter(|n| *n < 4096).ok_or_else(|| invalid("CPU ID"));
        let (start, end) = match token.split_once('-') {
            Some((a, b)) => (parse(a)?, parse(b)?),
            None => { let n = parse(token)?; (n, n) }
        };
        if start > end { return Err(invalid("CPU range")); }
        for n in start..=end {
            if !cpus.insert(n) { return Err(invalid("duplicate CPU ID")); }
        }
    }
    if cpus.is_empty() { return Err(invalid("empty CPU list")); }
    Ok(cpus.into_iter().collect())
}

pub fn policy_cpus(root: &Path, policy: u32) -> io::Result<Vec<u32>> {
    let p = root.join(format!("policy{policy}"));
    parse_cpu_list(&fs::read_to_string(p.join("related_cpus"))?)
}

/// Per-core counters, not the aggregate row. Duplicate/malformed core rows fail closed.
pub fn per_cpu(text: &str) -> io::Result<BTreeMap<u32, CpuTicks>> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim_start();
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(label) = parts.next() else { continue; };
        let Some(suffix) = label.strip_prefix("cpu") else { continue; };
        if suffix.is_empty() { continue; }
        let id = suffix.parse::<u32>().map_err(|_| invalid("CPU row ID"))?;
        let fields = parts.next().ok_or_else(|| invalid("CPU counters"))?;
        let counters = parse_cpu_stat(&format!("cpu {fields}")).ok_or_else(|| invalid("CPU counters"))?;
        if result.insert(id, counters).is_some() { return Err(invalid("duplicate CPU row")); }
    }
    Ok(result)
}

/// Time-weighted utilization across a stable group. Offline/missing/reset rows
/// invalidate this observation rather than falsely reporting an idle cluster.
pub fn group_utilization(cpus: &[u32], before: &BTreeMap<u32, CpuTicks>, after: &BTreeMap<u32, CpuTicks>) -> Option<u16> {
    if cpus.is_empty() { return None; }
    let mut total = 0u128;
    let mut busy = 0u128;
    let mut seen = BTreeSet::new();
    for id in cpus {
        if !seen.insert(id) { return None; }
        let a = before.get(id)?;
        let b = after.get(id)?;
        let elapsed = b.total.checked_sub(a.total)?;
        let idle = b.idle.checked_sub(a.idle)?;
        busy += u128::from(elapsed.checked_sub(idle)?);
        total += u128::from(elapsed);
    }
    if total == 0 { return None; }
    Some((busy * 10_000 / total) as u16)
}

/// KGSL exposes a percentage in some kernels as an integer, optionally with %.
/// Other formats (including busy/total pairs) must not be guessed.
pub fn parse_busy_percentage(text: &str) -> Option<u16> {
    let text = text.trim();
    let number = text.strip_suffix('%').unwrap_or(text).trim();
    let percent = number.parse::<u16>().ok()?;
    (percent <= 100).then(|| percent * 100)
}

fn optional_number(path: &Path) -> io::Result<Option<u64>> {
    match fs::read_to_string(path) {
        Ok(s) => s.trim().parse::<u64>().map(Some).map_err(|_| invalid("GPU frequency")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct GpuSample {
    pub busy_bps: Option<u16>,
    pub current_hz: Option<u64>,
    pub maximum_hz: Option<u64>,
}

/// Only the explicit Qualcomm KGSL interface. No probing arbitrary devfreq devices.
pub fn read_kgsl(root: &Path) -> io::Result<GpuSample> {
    let busy_bps = match fs::read_to_string(root.join("gpu_busy_percentage")) {
        Ok(s) => parse_busy_percentage(&s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let devfreq = root.join("devfreq");
    Ok(GpuSample {
        busy_bps,
        current_hz: optional_number(&devfreq.join("cur_freq"))?,
        maximum_hz: optional_number(&devfreq.join("max_freq"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn cpu_list_formats() {
        assert_eq!(parse_cpu_list("0-2, 5 7").unwrap(), vec![0, 1, 2, 5, 7]);
        assert!(parse_cpu_list("2-1").is_err());
        assert!(parse_cpu_list("0-2,2").is_err());
        assert!(parse_cpu_list("4096").is_err());
    }
    #[test] fn per_core_counters() {
        let a = per_cpu("cpu 1 2 3 4\ncpu0 10 0 0 20\ncpu1 30 0 0 40\nctxt 1").unwrap();
        let b = per_cpu("cpu0 20 0 0 30\ncpu1 60 0 0 40").unwrap();
        assert_eq!(group_utilization(&[0, 1], &a, &b), Some(8000));
        assert_eq!(group_utilization(&[0, 2], &a, &b), None);
    }
    #[test] fn reset_and_duplicate_group() {
        let a = per_cpu("cpu0 10 0 0 20").unwrap();
        let b = per_cpu("cpu0 5 0 0 10").unwrap();
        assert_eq!(group_utilization(&[0], &a, &b), None);
        assert_eq!(group_utilization(&[0, 0], &a, &a), None);
    }
    #[test] fn malformed_core_rows() {
        assert!(per_cpu("cpu0 1 2 3").is_err());
        assert!(per_cpu("cpu0 1 2 3 4\ncpu0 1 2 3 4").is_err());
    }
    #[test] fn kgsl_percentage() {
        assert_eq!(parse_busy_percentage(" 51 %\n"), Some(5100));
        assert_eq!(parse_busy_percentage("100"), Some(10_000));
        assert_eq!(parse_busy_percentage("101"), None);
        assert_eq!(parse_busy_percentage("100 200"), None);
    }
    #[test] fn missing_gpu_is_unknown() {
        let root = std::env::temp_dir().join(format!("socpulse-missing-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        assert_eq!(read_kgsl(&root).unwrap(), GpuSample::default());
    }
}
