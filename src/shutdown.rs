//! Cancellable read-only discovery subprocesses. Never used by installers.
use std::{
    cell::Cell,
    io::{self, Read},
    os::unix::process::CommandExt,
    process::{Command, Output, Stdio},
    thread,
    time::Duration,
};
thread_local! { static SCAN: Cell<bool> = const { Cell::new(false) }; }

pub(crate) fn scan_worker<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> thread::JoinHandle<T> {
    thread::spawn(move || {
        SCAN.with(|v| v.set(true));
        f()
    })
}
pub(crate) fn scan_cancelled() -> bool {
    SCAN.with(Cell::get) && crate::desktop::exit_requested()
}

pub(crate) fn output(cmd: &mut Command) -> io::Result<Output> {
    if !SCAN.with(Cell::get) {
        return cmd.output();
    }
    if scan_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Source check cancelled",
        ));
    }
    cancellable(cmd, scan_cancelled)
}
fn cancellable(cmd: &mut Command, cancelled: impl Fn() -> bool) -> io::Result<Output> {
    // Own process group. Only the read-only discovery worker can use this path.
    let mut child = cmd
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pgid = child.id() as i32;
    let mut out = child.stdout.take().expect("piped stdout");
    let mut err = child.stderr.take().expect("piped stderr");
    let stdout = thread::spawn(move || {
        let mut b = Vec::new();
        out.read_to_end(&mut b).map(|_| b)
    });
    let stderr = thread::spawn(move || {
        let mut b = Vec::new();
        err.read_to_end(&mut b).map(|_| b)
    });
    let mut interrupted = false;
    let status = loop {
        if cancelled() {
            // Do not reap leader before signalling group; PID cannot be reused.
            unsafe {
                libc::kill(-pgid, libc::SIGTERM);
            }
            thread::sleep(Duration::from_millis(200));
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
            interrupted = true;
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    let stdout = stdout
        .join()
        .map_err(|_| io::Error::other("Source stdout reader failed"))??;
    let stderr = stderr
        .join()
        .map_err(|_| io::Error::other("Source stderr reader failed"))??;
    if interrupted {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Source check cancelled",
        ));
    }
    Ok(Output {
        status: status?,
        stdout,
        stderr,
    })
}
pub(crate) fn scan_delay(duration: Duration) {
    if !SCAN.with(Cell::get) {
        thread::sleep(duration);
        return;
    }
    let start = std::time::Instant::now();
    while !scan_cancelled() && start.elapsed() < duration {
        thread::sleep(
            duration
                .saturating_sub(start.elapsed())
                .min(Duration::from_millis(100)),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v35_readonly_cancel_drains_group() {
        let start = std::time::Instant::now();
        let result = cancellable(
            Command::new("/bin/sh").args(["-c", "sleep 30 & wait"]),
            || start.elapsed() > Duration::from_millis(150),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    #[test]
    fn v35_readonly_output_preserved() {
        let result = cancellable(
            Command::new("/bin/sh").args(["-c", "printf hi; printf err >&2; exit 7"]),
            || false,
        )
        .unwrap();
        assert_eq!(result.status.code(), Some(7));
        assert_eq!(result.stdout, b"hi");
        assert_eq!(result.stderr, b"err");
    }
}
