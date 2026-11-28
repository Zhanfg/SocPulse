//! Blocking, one-shot Linux/Android event loop. No background polling thread.
//! ABI is intentionally restricted to 64-bit x86 and AArch64.
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::time::Duration;

const CLOEXEC: i32 = 0o2000000;
const NONBLOCK: i32 = 0o4000;
const EPOLLIN: u32 = 1;
const EPOLL_CTL_ADD: i32 = 1;
const CLOCK_MONOTONIC: i32 = 1;
const TIMER: u64 = 1;
const WAKE: u64 = 2;

#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(target_arch = "aarch64", repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent { events: u32, data: u64 }
#[repr(C)]
struct Timespec { sec: i64, nsec: i64 }
#[repr(C)]
struct Itimerspec { interval: Timespec, value: Timespec }

extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(epfd: i32, op: i32, fd: i32, event: *mut EpollEvent) -> i32;
    fn epoll_wait(epfd: i32, events: *mut EpollEvent, maxevents: i32, timeout: i32) -> i32;
    fn timerfd_create(clockid: i32, flags: i32) -> i32;
    fn timerfd_settime(fd: i32, flags: i32, new: *const Itimerspec, old: *mut Itimerspec) -> i32;
    fn eventfd(initval: u32, flags: i32) -> i32;
}

fn owned(fd: RawFd) -> io::Result<File> {
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: successful creation returned a fresh descriptor; File owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn check(ret: i32) -> io::Result<()> {
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
fn register(ep: &File, fd: &File, data: u64) -> io::Result<()> {
    let mut event = EpollEvent { events: EPOLLIN, data };
    // SAFETY: descriptors are live and event points to the architecture's ABI layout.
    check(unsafe { epoll_ctl(ep.as_raw_fd(), EPOLL_CTL_ADD, fd.as_raw_fd(), &mut event) })
}
fn drain(mut fd: &File) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    match fd.read_exact(&mut bytes) {
        Ok(()) => Ok(u64::from_ne_bytes(bytes)),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
        Err(e) => Err(e),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Events { pub timer: u64, pub wake: u64 }

pub struct Waker(File);
impl Waker {
    /// Multiple notifications coalesce in the eventfd counter.
    pub fn notify(&self) -> io::Result<()> {
        let mut fd = &self.0;
        fd.write_all(&1u64.to_ne_bytes())
    }
}

pub struct Reactor { epoll: File, timer: File, wake: File }
impl Reactor {
    pub fn new() -> io::Result<Self> {
        // SAFETY: Linux APIs take scalar values and return new descriptors.
        let epoll = owned(unsafe { epoll_create1(CLOEXEC) })?;
        let timer = owned(unsafe { timerfd_create(CLOCK_MONOTONIC, CLOEXEC | NONBLOCK) })?;
        let wake = owned(unsafe { eventfd(0, CLOEXEC | NONBLOCK) })?;
        register(&epoll, &timer, TIMER)?;
        register(&epoll, &wake, WAKE)?;
        Ok(Self { epoll, timer, wake })
    }
    pub fn waker(&self) -> io::Result<Waker> { Ok(Waker(self.wake.try_clone()?)) }
    fn set_timer(&self, delay: Duration) -> io::Result<()> {
        let sec = i64::try_from(delay.as_secs()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "timer overflow"))?;
        let spec = Itimerspec {
            interval: Timespec { sec: 0, nsec: 0 },
            value: Timespec { sec, nsec: i64::from(delay.subsec_nanos()) },
        };
        // SAFETY: valid descriptor and initialized timespec; no old-value buffer.
        check(unsafe { timerfd_settime(self.timer.as_raw_fd(), 0, &spec, std::ptr::null_mut()) })
    }
    /// One-shot timer: once delivered, no further timer wakeups occur until rearmed.
    pub fn arm(&self, delay: Duration) -> io::Result<()> {
        if delay.is_zero() { return Err(io::Error::new(io::ErrorKind::InvalidInput, "zero timer")); }
        self.set_timer(delay)
    }
    pub fn disarm(&self) -> io::Result<()> { self.set_timer(Duration::ZERO) }
    /// Wait indefinitely for a timer or notification. Interrupted calls restart.
    pub fn wait(&self) -> io::Result<Events> { self.wait_ms(-1) }
    pub fn wait_ms(&self, timeout_ms: i32) -> io::Result<Events> {
        if timeout_ms < -1 { return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid timeout")); }
        let mut ready = [EpollEvent { events: 0, data: 0 }; 2];
        let start = std::time::Instant::now();
        let mut remaining = timeout_ms;
        let count = loop {
            // SAFETY: ready provides two writable ABI-compatible entries.
            let n = unsafe { epoll_wait(self.epoll.as_raw_fd(), ready.as_mut_ptr(), 2, remaining) };
            if n >= 0 { break n as usize; }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted { return Err(e); }
            if timeout_ms >= 0 {
                let elapsed = start.elapsed().as_millis();
                if elapsed >= timeout_ms as u128 { return Ok(Events::default()); }
                remaining = timeout_ms - elapsed as i32;
            }
        };
        let mut result = Events::default();
        for event in ready.iter().take(count) {
            let data = event.data;
            match data {
                TIMER => result.timer = drain(&self.timer)?,
                WAKE => result.wake = drain(&self.wake)?,
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected event")),
            }
        }
        Ok(result)
    }
}

/// Proposed observation cadence, not a frequency or thermal policy.
/// Missing telemetry is retried at a moderate interval rather than treated as idle.
pub fn sample_interval(load_bps: Option<u16>) -> Duration {
    Duration::from_millis(match load_bps {
        Some(0..=500) => 2000,
        Some(501..=4000) => 750,
        Some(4001..=10_000) => 250,
        _ => 750,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn event_layout() {
        #[cfg(target_arch = "x86_64")]
        assert_eq!(std::mem::size_of::<EpollEvent>(), 12);
        #[cfg(target_arch = "aarch64")]
        assert_eq!(std::mem::size_of::<EpollEvent>(), 16);
        assert_eq!(std::mem::size_of::<Itimerspec>(), 32);
    }
    #[test] fn coalesced_wake_and_drain() {
        let r = Reactor::new().unwrap();
        let w = r.waker().unwrap();
        w.notify().unwrap();
        w.notify().unwrap();
        assert_eq!(r.wait_ms(1000).unwrap(), Events { timer: 0, wake: 2 });
        assert_eq!(r.wait_ms(0).unwrap(), Events::default());
    }
    #[test] fn one_shot_timer() {
        let r = Reactor::new().unwrap();
        r.arm(Duration::from_millis(2)).unwrap();
        assert_eq!(r.wait_ms(2000).unwrap(), Events { timer: 1, wake: 0 });
        assert_eq!(r.wait_ms(10).unwrap(), Events::default());
    }
    #[test] fn disarmed_timer_and_zero_duration() {
        let r = Reactor::new().unwrap();
        assert!(r.arm(Duration::ZERO).is_err());
        r.arm(Duration::from_secs(30)).unwrap();
        r.disarm().unwrap();
        assert_eq!(r.wait_ms(0).unwrap(), Events::default());
    }
    #[test] fn notifications_interrupt_wait() {
        let r = Reactor::new().unwrap();
        let w = r.waker().unwrap();
        let t = std::thread::spawn(move || w.notify().unwrap());
        assert_eq!(r.wait_ms(2000).unwrap().wake, 1);
        t.join().unwrap();
    }
    #[test] fn cadence_bounds() {
        assert_eq!(sample_interval(Some(0)).as_millis(), 2000);
        assert_eq!(sample_interval(Some(501)).as_millis(), 750);
        assert_eq!(sample_interval(Some(4001)).as_millis(), 250);
        assert_eq!(sample_interval(None).as_millis(), 750);
    }
}
