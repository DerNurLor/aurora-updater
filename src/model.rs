use chrono::{Local, NaiveTime, Timelike};
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Mode {
    Manual,
    Fixed,
    Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: Mode,
    pub times: String,
    pub interval: u64,
    pub auto_authorized: bool,

    pub pacman: bool,
    pub aur: bool,
    pub aur_backend: String,
    pub flatpak_user: bool,
    pub flatpak_system: bool,
    pub snap: bool,

    pub mirror_before: bool,
    pub cachy_mirrors: bool,
    pub countries: String,
    pub mirror_sort: String,
    pub mirror_latest: u32,
    pub mirror_count: u32,
    pub mirror_age: u32,

    pub packages: String,
    pub github: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Manual,
            times: "03:00, 19:00".into(),
            interval: 15,
            auto_authorized: false,

            pacman: true,
            aur: true,
            aur_backend: "auto".into(),
            flatpak_user: false,
            flatpak_system: false,
            snap: false,

            mirror_before: false,
            cachy_mirrors: false,
            countries: String::new(),
            mirror_sort: "rate".into(),
            mirror_latest: 20,
            mirror_count: 10,
            mirror_age: 24,

            packages: String::new(),
            github: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    pub name: String,
    pub items: Vec<String>,
    pub error: String,
    pub automatic: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub(crate) history: Vec<crate::activity::Entry>,
    pub(crate) aur_failure: Option<crate::activity::FailureMemo>,
    pub(crate) active_action: String,
    pub(crate) mirror_notice: String,
    pub(crate) mirror_retry_after: i64,

    // Persistent transaction diagnostics.
    pub result_kind: String,
    pub aur_report: String,

    pub busy: bool,
    pub status: String,
    pub checked_at: String,
    pub updated_at: String,
    pub last_result: String,
    pub last_attempt: i64,
    pub slots: Vec<String>,
    pub sources: Vec<Source>,
    pub hardware: String,
    pub kernels: Vec<String>,
    pub drivers: Vec<String>,
    pub installed: Vec<String>,
}

impl State {
    pub fn updates(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| s.automatic && s.error.is_empty())
            .map(|s| s.items.len())
            .sum()
    }
}

pub fn directory() -> PathBuf {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(".local/state")
        });

    base.join("aurora-updater")
}

pub fn init() -> io::Result<()> {
    let dir = directory();
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn file(name: &str) -> PathBuf {
    directory().join(name)
}

pub fn read<T: for<'a> Deserialize<'a> + Default>(name: &str) -> T {
    fs::read(file(name))
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

pub fn write<T: Serialize>(name: &str, value: &T) -> io::Result<()> {
    init()?;

    let path = file(name);
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));

    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;

    fs::write(&temp, bytes)?;
    fs::rename(temp, path)?;
    Ok(())
}

pub fn exists(name: &str) -> bool {
    Path::new("/usr/bin").join(name).is_file()
        || env::var_os("PATH")
            .map(|p| env::split_paths(&p).any(|p| p.join(name).is_file()))
            .unwrap_or(false)
}

pub fn valid_package(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name.len() <= 150
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'@' | b'.' | b'_' | b'+' | b'-'))
}

pub fn package_list(text: &str) -> Result<Vec<String>, String> {
    let mut list = Vec::new();

    for name in text.split(|c: char| c.is_whitespace() || c == ',') {
        if name.is_empty() {
            continue;
        }

        if !valid_package(name) {
            return Err(format!("Invalid package: {name}"));
        }

        if !list.iter().any(|p| p == name) {
            list.push(name.to_owned());
        }
    }

    if list.len() > 200 {
        return Err("Maximum 200 queued packages".into());
    }

    Ok(list)
}

pub fn valid_repo(repo: &str) -> bool {
    let parts: Vec<_> = repo.split('/').collect();

    parts.len() == 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && *p != "."
                && *p != ".."
                && p.len() <= 100
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        })
}

pub fn due_slot(
    cfg: &Config,
    completed: &[String],
    now: chrono::DateTime<Local>,
) -> Option<String> {
    if cfg.mode != Mode::Fixed {
        return None;
    }

    let current = now.hour() * 60 + now.minute();

    for item in cfg.times.split(|c: char| c == ',' || c.is_whitespace()) {
        let Ok(time) = NaiveTime::parse_from_str(item, "%H:%M") else {
            continue;
        };

        let scheduled = time.hour() * 60 + time.minute();

        if current >= scheduled && current - scheduled <= 10 {
            let key = format!("{} {}", now.format("%Y-%m-%d"), time.format("%H:%M"));

            if !completed.contains(&key) {
                return Some(key);
            }
        }
    }

    None
}

pub fn validate(cfg: &Config) -> Result<(), String> {
    if !matches!(cfg.aur_backend.as_str(), "auto" | "paru" | "yay") {
        return Err("Invalid AUR helper".into());
    }

    package_list(&cfg.packages)?;

    if cfg.mode == Mode::Fixed {
        let times: Vec<_> = cfg
            .times
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect();

        if times.is_empty()
            || times
                .iter()
                .any(|s| NaiveTime::parse_from_str(s, "%H:%M").is_err())
        {
            return Err("Use HH:MM, HH:MM for scheduled times".into());
        }
    }

    if !matches!(cfg.mirror_sort.as_str(), "rate" | "age" | "score" | "delay") {
        return Err("Invalid mirror sorting method".into());
    }

    if !cfg
        .countries
        .bytes()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, b',' | b' ' | b'.' | b'-'))
        || cfg.countries.starts_with('-')
    {
        return Err("Invalid country filter".into());
    }

    if !(1..=100).contains(&cfg.mirror_count)
        || !(1..=100).contains(&cfg.mirror_latest)
        || !(1..=168).contains(&cfg.mirror_age)
        || cfg.mirror_count > cfg.mirror_latest
    {
        return Err("Invalid mirror limits".into());
    }

    if cfg.github.split_whitespace().any(|r| !valid_repo(r)) {
        return Err("GitHub repository format: owner/repository".into());
    }

    Ok(())
}

pub fn request(action: &str) -> io::Result<()> {
    if !matches!(
        action,
        "check" | "update" | "mirrors" | "auth" | "auth-close"
    ) {
        return Err(io::Error::other("Invalid request"));
    }

    init()?;
    if crate::desktop::exit_requested() {
        return Err(io::Error::other("Aurora is exiting"));
    }

    fs::write(file(&format!("request-{action}")), [])
}

pub fn take_request(action: &str) -> bool {
    fs::remove_file(file(&format!("request-{action}"))).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn package_validation() {
        assert!(valid_package("linux-cachyos-lts"));
        assert!(valid_package("nvidia-open-dkms"));
        assert!(!valid_package("--overwrite"));
        assert!(!valid_package("foo;id"));
        assert!(!valid_package("../package"));
        assert!(!valid_package("foo/bar"));
        assert!(!valid_package(""));
    }

    #[test]
    fn package_deduplication() {
        let p = package_list("linux linux,mesa").unwrap();
        assert_eq!(p, vec!["linux", "mesa"]);
    }

    #[test]
    fn github_validation() {
        assert!(valid_repo("rust-lang/rust"));
        assert!(!valid_repo("https://example.com"));
        assert!(!valid_repo("../test"));
        assert!(!valid_repo("foo/bar/baz"));
    }

    #[test]
    fn configuration_defaults() {
        let cfg = Config::default();
        assert_eq!(cfg.mode, Mode::Manual);
        assert!(validate(&cfg).is_ok());
        assert!(!cfg.auto_authorized);
    }

    #[test]
    fn schedule_is_not_repeated() {
        let cfg = Config {
            mode: Mode::Fixed,
            times: "15:30".into(),
            auto_authorized: true,
            ..Default::default()
        };

        let now = Local
            .with_ymd_and_hms(2026, 12, 6, 15, 31, 0)
            .single()
            .unwrap();

        let slot = due_slot(&cfg, &[], now).unwrap();
        assert!(due_slot(&cfg, &[slot], now).is_none());
    }

    #[test]
    fn reject_invalid_schedule() {
        let cfg = Config {
            mode: Mode::Fixed,
            times: "25:90".into(),
            auto_authorized: true,
            ..Default::default()
        };

        assert!(validate(&cfg).is_err());
    }
}

pub fn operation_lock() -> io::Result<std::fs::File> {
    init()?;

    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(file("operation.lock"))
}

#[cfg(test)]
mod configuration_regression {
    use super::*;

    #[test]
    fn schedule_without_automatic_permission() {
        let cfg = Config {
            mode: Mode::Fixed,
            times: "03:00, 19:30".into(),
            auto_authorized: false,
            ..Default::default()
        };

        assert!(validate(&cfg).is_ok());
        assert!(!cfg.auto_authorized);
    }

    #[test]
    fn invalid_time_still_rejected() {
        let cfg = Config {
            mode: Mode::Fixed,
            times: "25:90".into(),
            ..Default::default()
        };

        assert!(validate(&cfg).is_err());
    }
}
