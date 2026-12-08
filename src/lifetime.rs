//! User-owned persistent authorization controller. No new root endpoint.
use crate::model::{self, Config};
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SCOPE: &str = "aurora-auth-lifetime.scope";
const SOURCE: &str = include_str!("lifetime_session.py");
const AUTH: &str = include_str!("auth_session.py");

pub(crate) struct Session {
    child: Option<Child>,
    input: Option<ChildStdin>,
    output: Receiver<String>,
}

impl Session {
    pub(crate) fn start() -> Result<Self, String> {
        crate::backend::resource::scope_idle_named(SCOPE)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(model::file("authorization.log"))
            .map_err(|e| e.to_string())?;
        let mut child = Command::new("/usr/bin/systemd-run")
            .args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--expand-environment=no",
                "--unit=aurora-auth-lifetime.scope",
                "--",
                "/usr/bin/python3",
                "-I",
                "-S",
                "-c",
                SOURCE,
                AUTH,
            ])
            .arg(exe)
            .arg(std::process::id().to_string())
            .env_remove("AURORA_AUTH_SESSION")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| format!("Cannot launch authorization: {e}"))?;
        let input = child.stdin.take().ok_or("Missing authorization input")?;
        let stdout = child.stdout.take().ok_or("Missing authorization output")?;
        let (tx, output) = mpsc::sync_channel(4);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(s) if s.len() <= 64 => {
                        if tx.send(s).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        });
        let session = Self {
            child: Some(child),
            input: Some(input),
            output,
        };
        match session.output.recv_timeout(Duration::from_secs(240)) {
            Ok(s) if s == "READY" => Ok(session),
            _ => Err(
                "Administrator authorization unavailable or cancelled. See authorization.log."
                    .into(),
            ),
        }
    }

    pub(crate) fn alive(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub(crate) fn submit(&mut self, action: &str) -> Result<u8, String> {
        if !matches!(action, "update" | "mirrors") || !self.alive() {
            return Err("Administrator session unavailable".into());
        }
        let input = self.input.as_mut().ok_or("Administrator channel closed")?;
        writeln!(input, "{action}")
            .and_then(|_| input.flush())
            .map_err(|e| e.to_string())?;
        // Never time out or kill a running package transaction. If the channel closes,
        // existing resource recovery/operation locks still prevent competing jobs.
        let reply = self
            .output
            .recv()
            .map_err(|_| "Authorization channel closed during operation")?;
        let code = reply
            .strip_prefix("RESULT ")
            .and_then(|n| n.parse::<u8>().ok())
            .ok_or("Invalid authorization reply")?;
        Ok(code)
    }

    pub(crate) fn close(mut self) {
        // Closing the write end is also the crash/disconnect protocol. The controller
        // waits for its active transaction scopes before invalidating the ticket.
        self.input.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.input.take();
        if let Some(mut child) = self.child.take() {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

pub(crate) fn required(cfg: &Config, action: &str) -> bool {
    action == "mirrors" || cfg.pacman || cfg.aur || cfg.flatpak_system || cfg.snap
}

fn read_start(pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    raw.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)
        .map(str::to_owned)
}

fn phase_from(
    v: &serde_json::Value,
    now: f64,
    boot: &str,
    process_start: Option<&str>,
) -> &'static str {
    let timestamp = v["time"].as_f64().unwrap_or(-1.0);
    let max_age = if v["phase"].as_str() == Some("authorizing") {
        240.0
    } else {
        30.0
    };
    if !(-2.0..=max_age).contains(&(now - timestamp))
        || v["boot"].as_str() != Some(boot)
        || process_start.is_none()
        || v["start"].as_str() != process_start
    {
        return "Unavailable";
    }
    match v["phase"].as_str() {
        Some("authorizing") => "Authorizing",
        Some("ready") => "Authorized",
        Some("running") => "Authorized — transaction running",
        Some("expired") => "Expired — authorize again",
        _ => "Unavailable",
    }
}

pub(crate) fn status() -> &'static str {
    let v: serde_json::Value = model::read("auth-lifetime.json");
    let Some(pid) = v["pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 1)
    else {
        return "Unavailable";
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    phase_from(&v, now, boot.trim(), read_start(pid).as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lifetime_manual_privilege_policy() {
        let c = Config {
            pacman: false,
            aur: false,
            flatpak_system: false,
            snap: false,
            flatpak_user: true,
            ..Config::default()
        };
        assert!(!required(&c, "update"));
        assert!(required(&c, "mirrors"));
        assert!(required(&Config::default(), "update"));
    }
    #[test]
    fn lifetime_stale_status_not_authorized() {
        let v = serde_json::json!({"time": 100.0,"boot":"b","start":"s","phase":"ready"});
        assert_eq!(phase_from(&v, 105.0, "b", Some("s")), "Authorized");
        assert_eq!(phase_from(&v, 131.0, "b", Some("s")), "Unavailable");
        assert_eq!(phase_from(&v, 105.0, "other", Some("s")), "Unavailable");
        assert_eq!(phase_from(&v, 105.0, "b", Some("reused")), "Unavailable");
    }
}
