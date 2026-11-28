use socpulse::{discover, parse_cpu_stat, plan, utilization_bps};
use std::{fs, path::Path, process::ExitCode, thread, time::Duration};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("probe") => {
            let percent: u8 = args.next().unwrap_or_else(|| "70".into()).parse()?;
            if !(1..=100).contains(&percent) || args.next().is_some() {
                return Err("usage: socpulse probe [1..100]".into());
            }
            for p in discover(Path::new("/sys/devices/system/cpu/cpufreq"))? {
                println!("policy{} hardware={}..{}kHz current={}..{}kHz plan={:?}",
                    p.id, p.hardware_min, p.hardware_max, p.current_min, p.current_max, plan(&p, percent));
            }
        }
        Some("load") if args.next().is_none() => {
            let a = parse_cpu_stat(&fs::read_to_string("/proc/stat")?).ok_or("invalid /proc/stat")?;
            thread::sleep(Duration::from_millis(250));
            let b = parse_cpu_stat(&fs::read_to_string("/proc/stat")?).ok_or("invalid /proc/stat")?;
            let value = utilization_bps(a, b).ok_or("invalid counter delta")?;
            println!("cpu utilization: {}.{:02}%", value / 100, value % 100);
        }
        #[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")))]
        Some("watch") => {
            use socpulse::runtime::{sample_interval, Reactor};
            let count: u16 = args.next().unwrap_or_else(|| "10".into()).parse()?;
            if !(1..=1000).contains(&count) || args.next().is_some() {
                return Err("usage: socpulse watch [1..1000]".into());
            }
            let reactor = Reactor::new()?;
            let mut previous = parse_cpu_stat(&fs::read_to_string("/proc/stat")?).ok_or("invalid /proc/stat")?;
            let mut load = None;
            for _ in 0..count {
                reactor.arm(sample_interval(load))?;
                while reactor.wait()?.timer == 0 {}
                let current = parse_cpu_stat(&fs::read_to_string("/proc/stat")?).ok_or("invalid /proc/stat")?;
                load = utilization_bps(previous, current);
                previous = current;
                match load {
                    Some(v) => println!("cpu utilization: {}.{:02}%", v / 100, v % 100),
                    None => println!("cpu utilization: unknown"),
                }
            }
        }
        _ => return Err("usage: socpulse probe [percent] | load | watch [count]".into()),
    }
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { eprintln!("socpulse: {e}"); ExitCode::FAILURE }
    }
}
