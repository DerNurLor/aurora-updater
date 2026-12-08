//! Bounded Linux runtime utilities. No background processes or resource limits.
use std::{
    ffi::CString,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
    time::{Duration, Instant},
};

// Watch the directory, not individual files: state writers use atomic rename.
// A timeout always rechecks state if inotify is unavailable or events overflow.
pub(crate) struct Wake(Option<OwnedFd>);
impl Wake {
    pub(crate) fn new() -> Self {
        let path = crate::model::directory();
        Self::at(&path)
    }
    fn at(path: &Path) -> Self {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return Self(None);
        };
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Self(None);
        }
        // SAFETY: successful inotify_init1 returns a fresh owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mask = libc::IN_MODIFY
            | libc::IN_CLOSE_WRITE
            | libc::IN_MOVED_TO
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF;
        if unsafe { libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), mask) } < 0 {
            return Self(None);
        }
        Self(Some(fd))
    }
    pub(crate) fn wait(&mut self, timeout: Duration, names: &[&str]) {
        let start = Instant::now();
        let Some(fd) = self.0.as_ref() else {
            std::thread::sleep(timeout);
            return;
        };
        let mut bytes = [0u8; 8192];
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return;
            }
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
            let rc = unsafe { libc::poll(&mut p, 1, ms) };
            if rc == 0 {
                return;
            }
            if rc < 0 || p.revents & libc::POLLIN == 0 {
                self.0 = None;
                std::thread::sleep(timeout.saturating_sub(start.elapsed()));
                return;
            }
            let n = unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                self.0 = None;
                std::thread::sleep(timeout.saturating_sub(start.elapsed()));
                return;
            }
            if n == 0 {
                self.0 = None;
                return;
            }
            let (hit, lost) = relevant(&bytes[..n as usize], names);
            if lost {
                self.0 = None;
                return;
            }
            if hit {
                return;
            }
        }
    }
}

fn relevant(bytes: &[u8], names: &[&str]) -> (bool, bool) {
    let mut at = 0;
    let mut hit = false;
    while at + 16 <= bytes.len() {
        let mask = u32::from_ne_bytes(bytes[at + 4..at + 8].try_into().unwrap());
        let len = u32::from_ne_bytes(bytes[at + 12..at + 16].try_into().unwrap()) as usize;
        let Some(end) = at.checked_add(16).and_then(|v| v.checked_add(len)) else {
            return (true, true);
        };
        if end > bytes.len() {
            return (true, true);
        }
        if mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
            return (true, true);
        }
        if mask & libc::IN_Q_OVERFLOW != 0 {
            hit = true;
        }
        let name = &bytes[at + 16..end];
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        if names.iter().any(|n| n.as_bytes() == name) {
            hit = true;
        }
        at = end;
    }
    (hit || at != bytes.len(), false)
}

// Same 64 KiB history window as V3.3, with append-only reads and rotation detection.
const TAIL_LIMIT: usize = 65536;
#[derive(Default)]
pub(crate) struct LogTail {
    identity: Option<(u64, u64)>,
    offset: u64,
    bytes: Vec<u8>,
}
impl LogTail {
    pub(crate) fn read(&mut self, path: &Path) -> String {
        let result = self.refresh(path);
        if result.is_err() {
            self.identity = None;
            self.offset = 0;
            self.bytes.clear();
        }
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn refresh(&mut self, path: &Path) -> io::Result<()> {
        let mut f = File::open(path)?;
        let m = f.metadata()?;
        if !m.is_file() {
            return Err(io::Error::other("Log is not a regular file"));
        }
        let id = (m.dev(), m.ino());
        let size = m.len();
        if self.identity != Some(id)
            || size <= self.offset
            || size - self.offset >= TAIL_LIMIT as u64
        {
            self.bytes.clear();
            self.offset = size.saturating_sub(TAIL_LIMIT as u64);
            self.identity = Some(id);
        }
        f.seek(SeekFrom::Start(self.offset))?;
        let mut added = Vec::new();
        // Read a bounded snapshot even if a writer appends concurrently.
        f.take(size.saturating_sub(self.offset))
            .read_to_end(&mut added)?;
        self.offset += added.len() as u64;
        self.bytes.extend_from_slice(&added);
        let excess = self.bytes.len().saturating_sub(TAIL_LIMIT);
        self.bytes.drain(..excess);
        Ok(())
    }
}

pub(crate) fn own_memory() -> String {
    match std::fs::read_to_string("/proc/self/smaps_rollup") {
        Ok(s) => s
            .lines()
            .find(|line| line.starts_with("Pss:"))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|n| n.parse::<u64>().ok())
            .map(|n| {
                format!(
                    "GUI PSS: {:.1} MiB (GUI only; excludes daemon, helpers and GPU allocations)",
                    n as f64 / 1024.0
                )
            })
            .unwrap_or_else(|| "GUI memory unavailable".into()),
        Err(_) => "GUI memory unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};
    fn temp() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "aurora-runtime-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&path).unwrap();
        path
    }
    #[test]
    fn v34_incremental_tail_rotation_truncation() {
        let dir = temp();
        let path = dir.join("log");
        let mut t = LogTail::default();
        fs::write(&path, b"first\n").unwrap();
        assert_eq!(t.read(&path), "first\n");
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"second\n")
            .unwrap();
        assert_eq!(t.read(&path), "first\nsecond\n");
        fs::write(&path, b"x").unwrap();
        assert_eq!(t.read(&path), "x");
        fs::rename(&path, dir.join("old")).unwrap();
        fs::write(&path, b"new").unwrap();
        assert_eq!(t.read(&path), "new");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn v34_tail_bounded() {
        let dir = temp();
        let path = dir.join("log");
        fs::write(&path, vec![b'a'; TAIL_LIMIT * 3]).unwrap();
        let mut t = LogTail::default();
        assert_eq!(t.read(&path).len(), TAIL_LIMIT);
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"end")
            .unwrap();
        let s = t.read(&path);
        assert_eq!(s.len(), TAIL_LIMIT);
        assert!(s.ends_with("end"));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn v34_inotify_filters_names_and_wakes() {
        let dir = temp();
        let mut w = Wake::at(&dir);
        assert!(w.0.is_some());
        fs::write(dir.join("unrelated"), b"x").unwrap();
        let start = Instant::now();
        w.wait(Duration::from_millis(40), &["wanted"]);
        assert!(start.elapsed() >= Duration::from_millis(30));
        fs::write(dir.join("wanted"), b"x").unwrap();
        // Check the actual queued kernel event without wall-clock race assertions.
        let fd = w.0.as_ref().unwrap().as_raw_fd();
        let mut buf = [0u8; 8192];
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        assert!(n > 0);
        assert!(relevant(&buf[..n as usize], &["wanted"]).0);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn v34_malformed_event_falls_back() {
        assert!(relevant(&[0; 7], &["x"]).0);
    }
}
