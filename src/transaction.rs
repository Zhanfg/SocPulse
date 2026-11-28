//! A single-operation transaction protocol for isolated test backends.
//! No live sysfs actuator is supplied. Real sysfs has no atomic compare-and-set.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    pub identity: u64,
    pub minimum: u64,
    pub maximum: u64,
}

pub trait Actuator {
    fn observe(&self, policy: u32) -> io::Result<Snapshot>;
    /// Must compare the entire snapshot and apply atomically or report false.
    /// This is a contract for fixtures, not a guarantee available on sysfs.
    fn compare_set(&mut self, policy: u32, expected: Snapshot, maximum: u64) -> io::Result<bool>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase { Prepared, Applied }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub policy: u32,
    pub before: Snapshot,
    pub target: u64,
    pub phase: Phase,
}

impl Record {
    fn validate(self) -> io::Result<Self> {
        if self.before.minimum == 0 || self.target < self.before.minimum
            || self.target >= self.before.maximum {
            return Err(invalid("unsafe transaction bounds"));
        }
        Ok(self)
    }
    fn encode(self) -> String {
        let phase = match self.phase { Phase::Prepared => "prepared", Phase::Applied => "applied" };
        format!("SP1 {} {} {} {} {} {}\n", self.policy, self.before.identity,
            self.before.minimum, self.before.maximum, self.target, phase)
    }
    fn decode(s: &str) -> io::Result<Self> {
        let mut it = s.split_whitespace();
        if it.next() != Some("SP1") { return Err(invalid("journal version")); }
        let policy = it.next().and_then(|s| s.parse().ok()).ok_or_else(|| invalid("policy"))?;
        let mut number = || it.next().and_then(|s| s.parse::<u64>().ok()).ok_or_else(|| invalid("journal number"));
        let identity = number()?;
        let minimum = number()?;
        let maximum = number()?;
        let target = number()?;
        let phase = match it.next() {
            Some("prepared") => Phase::Prepared,
            Some("applied") => Phase::Applied,
            _ => return Err(invalid("journal phase")),
        };
        if it.next().is_some() { return Err(invalid("trailing journal data")); }
        Self { policy, before: Snapshot { identity, minimum, maximum }, target, phase }.validate()
    }
    fn after(self) -> Snapshot { Snapshot { maximum: self.target, ..self.before } }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Store in a trusted private directory. Holds an exclusive OS file lock
/// until drop. Never opens a transaction from a different kernel boot.
pub struct Journal { directory: PathBuf, _lock: File }

/// Create a private journal directory without changing an existing directory.
pub fn create_private_directory(directory: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(directory)
}

fn validate_boot_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

impl Journal {
    pub fn open(directory: &Path) -> io::Result<Self> {
        let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        Self::open_for_boot(directory, id.trim())
    }
    fn open_for_boot(directory: &Path, id: &str) -> io::Result<Self> {
        if !validate_boot_id(id) { return Err(invalid("invalid boot identity")); }
        let meta = fs::symlink_metadata(directory)?;
        if !meta.file_type().is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(invalid("private journal directory required"));
        }
        let lock = OpenOptions::new().read(true).write(true).create(true)
            .truncate(false).mode(0o600).open(directory.join("owner.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let boot = directory.join("boot");
        match fs::read_to_string(&boot) {
            Ok(saved) if saved.trim() == id => {}
            Ok(_) => return Err(invalid("journal belongs to another boot")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Refuse to adopt legacy or interrupted transactions without a boot ID.
                for path in ["transaction", "transaction.next"] {
                    match fs::symlink_metadata(directory.join(path)) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                        Ok(_) => return Err(invalid("unbound journal record")),
                    }
                }
                let mut f = OpenOptions::new().write(true).create_new(true)
                    .mode(0o600).open(boot)?;
                writeln!(f, "{id}")?;
                f.sync_all()?;
                File::open(directory)?.sync_all()?;
            }
            Err(e) => return Err(e),
        }
        Ok(Self { directory: directory.to_path_buf(), _lock: lock })
    }
    fn path(&self) -> PathBuf { self.directory.join("transaction") }
    fn sync_directory(&self) -> io::Result<()> { File::open(&self.directory)?.sync_all() }
    pub fn read(&self) -> io::Result<Option<Record>> {
        match fs::read_to_string(self.path()) {
            Ok(s) => Ok(Some(Record::decode(&s)?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn store(&self, record: Record) -> io::Result<()> {
        let temporary = self.directory.join("transaction.next");
        // A stale temporary file is not authoritative; fail closed.
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
        f.write_all(record.encode().as_bytes())?;
        f.sync_all()?;
        fs::rename(temporary, self.path())?;
        self.sync_directory()
    }
    fn clear(&self) -> io::Result<()> {
        fs::remove_file(self.path())?;
        self.sync_directory()
    }
    pub fn apply<A: Actuator>(&mut self, backend: &mut A, policy: u32, target: u64) -> io::Result<Outcome> {
        if self.read()?.is_some() { return Ok(Outcome::Pending); }
        let before = backend.observe(policy)?;
        let mut r = Record { policy, before, target, phase: Phase::Prepared }.validate()?;
        self.store(r)?;
        if !backend.compare_set(policy, before, target)? { return Ok(Outcome::Conflict); }
        if backend.observe(policy)? != r.after() { return Ok(Outcome::Conflict); }
        r.phase = Phase::Applied;
        self.store(r)?;
        Ok(Outcome::Applied)
    }
    pub fn recover<A: Actuator>(&mut self, backend: &mut A) -> io::Result<Outcome> {
        let Some(r) = self.read()? else { return Ok(Outcome::NoRecord); };
        let observed = backend.observe(r.policy)?;
        if observed == r.before {
            self.clear()?;
            return Ok(Outcome::AlreadyRestored);
        }
        if observed != r.after() { return Ok(Outcome::Conflict); }
        // A crash between actuation and confirmation cannot prove ownership.
        // Never restore a prepared record that merely matches the target.
        if r.phase == Phase::Prepared { return Ok(Outcome::Ambiguous); }
        if !backend.compare_set(r.policy, observed, r.before.maximum)? {
            return Ok(Outcome::Conflict);
        }
        if backend.observe(r.policy)? != r.before { return Ok(Outcome::Conflict); }
        self.clear()?;
        Ok(Outcome::Restored)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome { Applied, Restored, AlreadyRestored, NoRecord, Conflict, Ambiguous, Pending }

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let p = std::env::temp_dir().join(format!("socpulse-journal-{}-{t}", std::process::id()));
            create_private_directory(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    struct Fake { snapshot: Snapshot, reject: bool, writes: usize }
    impl Fake {
        fn new() -> Self { Self { snapshot: Snapshot { identity: 5, minimum: 300, maximum: 2000 }, reject: false, writes: 0 } }
    }
    impl Actuator for Fake {
        fn observe(&self, _: u32) -> io::Result<Snapshot> { Ok(self.snapshot) }
        fn compare_set(&mut self, _: u32, expected: Snapshot, maximum: u64) -> io::Result<bool> {
            if self.reject || expected != self.snapshot { return Ok(false); }
            self.snapshot.maximum = maximum;
            self.writes += 1;
            Ok(true)
        }
    }
    #[test]
    fn durable_apply_and_reopen_recover() {
        let dir = Temp::new();
        let mut backend = Fake::new();
        let mut j = Journal::open(&dir.0).unwrap();
        assert_eq!(j.apply(&mut backend, 4, 1200).unwrap(), Outcome::Applied);
        assert_eq!(j.read().unwrap().unwrap().phase, Phase::Applied);
        drop(j);
        let mut reopened = Journal::open(&dir.0).unwrap();
        assert_eq!(reopened.recover(&mut backend).unwrap(), Outcome::Restored);
        assert_eq!(backend.snapshot.maximum, 2000);
        assert_eq!(backend.writes, 2);
        assert!(reopened.read().unwrap().is_none());
    }
    #[test]
    fn pending_blocks_second_apply() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        j.apply(&mut b, 4, 1200).unwrap();
        assert_eq!(j.apply(&mut b, 4, 900).unwrap(), Outcome::Pending);
        assert_eq!(b.writes, 1);
    }
    #[test]
    fn changed_vendor_cap_is_not_overwritten() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        j.apply(&mut b, 4, 1200).unwrap();
        b.snapshot.maximum = 1000;
        assert_eq!(j.recover(&mut b).unwrap(), Outcome::Conflict);
        assert_eq!(b.snapshot.maximum, 1000);
        assert!(j.read().unwrap().is_some());
    }
    #[test]
    fn replaced_policy_is_not_restored() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        j.apply(&mut b, 4, 1200).unwrap();
        b.snapshot.identity = 6;
        assert_eq!(j.recover(&mut b).unwrap(), Outcome::Conflict);
        assert_eq!(b.writes, 1);
    }
    #[test]
    fn intent_without_write_clears() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        b.reject = true;
        assert_eq!(j.apply(&mut b, 4, 1200).unwrap(), Outcome::Conflict);
        assert_eq!(j.recover(&mut b).unwrap(), Outcome::AlreadyRestored);
        assert_eq!(b.writes, 0);
    }
    #[test]
    fn intent_after_unconfirmed_write_is_ambiguous() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        j.store(Record { policy: 4, before: b.snapshot, target: 1200, phase: Phase::Prepared }).unwrap();
        b.snapshot.maximum = 1200;
        assert_eq!(j.recover(&mut b).unwrap(), Outcome::Ambiguous);
        assert_eq!(b.writes, 0);
    }
    #[test]
    fn malformed_record_fails_closed() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        fs::write(j.path(), "SP1 broken").unwrap();
        let mut b = Fake::new();
        assert!(j.apply(&mut b, 4, 1200).is_err());
        assert_eq!(b.writes, 0);
    }
    #[test]
    fn journal_failure_prevents_actuation() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        fs::write(dir.0.join("transaction.next"), "stale").unwrap();
        let mut b = Fake::new();
        assert!(j.apply(&mut b, 4, 1200).is_err());
        assert_eq!(b.writes, 0);
    }
    #[test]
    fn invalid_bounds_rejected() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        for target in [0, 299, 2000, 2001] { assert!(j.apply(&mut b, 4, target).is_err()); }
        assert_eq!(b.writes, 0);
        assert!(j.read().unwrap().is_none());
    }
    #[test]
    fn no_record_is_noop() {
        let dir = Temp::new();
        let mut j = Journal::open(&dir.0).unwrap();
        let mut b = Fake::new();
        assert_eq!(j.recover(&mut b).unwrap(), Outcome::NoRecord);
    }

    #[test]
    fn second_owner_rejected_until_drop() {
        let dir = Temp::new();
        let a = Journal::open(&dir.0).unwrap();
        assert!(Journal::open(&dir.0).is_err());
        drop(a);
        assert!(Journal::open(&dir.0).is_ok());
    }
    #[test]
    fn foreign_boot_rejected_without_touching_record() {
        let dir = Temp::new();
        let mut j = Journal::open_for_boot(&dir.0, "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap();
        let mut b = Fake::new();
        j.apply(&mut b, 4, 1200).unwrap();
        let saved = fs::read(dir.0.join("transaction")).unwrap();
        drop(j);
        assert!(Journal::open_for_boot(&dir.0, "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").is_err());
        assert_eq!(fs::read(dir.0.join("transaction")).unwrap(), saved);
    }
    #[test]
    fn unbound_record_cannot_be_adopted() {
        let dir = Temp::new();
        fs::write(dir.0.join("transaction"), "legacy").unwrap();
        assert!(Journal::open(&dir.0).is_err());
    }
    #[test]
    fn permissive_directory_rejected() {
        let dir = Temp::new();
        fs::set_permissions(&dir.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Journal::open(&dir.0).is_err());
    }
}
