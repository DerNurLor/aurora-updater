//! Non-privileged policy for the existing verified root mirror helper.
//! Never modifies pacman configuration. No success claim from syntax alone.
use std::{
    fs,
    io::{self, Read},
    path::Path,
    time::{Duration, SystemTime},
};
const MAX_BYTES: u64 = 256 * 1024;
pub(super) const ARCH_LIST: &str = "/etc/pacman.d/mirrorlist";
const MAX_AGE: Duration = Duration::from_secs(7 * 86400);

pub(super) fn usable_syntax(data: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let mut count = 0;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        let url = value.trim();
        if key.trim() != "Server"
            || !url.starts_with("https://")
            || url.chars().any(char::is_whitespace)
            || !url.contains("$repo")
            || !url.contains("$arch")
        {
            return false;
        }
        count += 1;
    }
    count > 0
}
pub(super) fn snapshot(path: &Path) -> io::Result<Vec<u8>> {
    let f = fs::File::open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("Not a regular mirror list"));
    }
    let mut bytes = Vec::new();
    f.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES || !usable_syntax(&bytes) {
        return Err(io::Error::other(
            "Mirror list is empty or not an HTTPS Server list",
        ));
    }
    Ok(bytes)
}
pub(super) fn recent(path: &Path, now: SystemTime) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .is_some_and(|age| age < MAX_AGE)
}
pub(super) fn transient(error: &str) -> bool {
    let s = error.to_ascii_lowercase();
    // Restrict fallback to the known read-only mirrorstatus retrieval failure.
    s.contains("failed to retrieve mirrorstatus data")
        && [
            "timeout",
            "timed out",
            "temporary failure",
            "connection reset",
            "http error 503",
            "http error 429",
        ]
        .iter()
        .any(|n| s.contains(*n))
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Rank,
    Recent,
    Cooldown,
}
pub(super) fn decision(
    explicit: bool,
    valid: bool,
    fresh: bool,
    retry_after: i64,
    now: i64,
) -> Decision {
    if explicit || !valid {
        Decision::Rank
    } else if fresh {
        Decision::Recent
    } else if retry_after
        .checked_sub(now)
        .is_some_and(|n| (1..=3600).contains(&n))
    {
        Decision::Cooldown
    } else {
        Decision::Rank
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v35_mirror_decision_respects_manual_and_invalid_lists() {
        assert_eq!(decision(true, true, true, 110, 100), Decision::Rank);
        assert_eq!(decision(false, false, true, 110, 100), Decision::Rank);
        assert_eq!(decision(false, true, true, 0, 100), Decision::Recent);
        assert_eq!(decision(false, true, false, 110, 100), Decision::Cooldown);
        assert_eq!(decision(false, true, false, 100, 100), Decision::Rank);
        assert_eq!(decision(false, true, false, 5000, 100), Decision::Rank);
    }
    #[test]
    fn v35_mirror_syntax() {
        assert!(usable_syntax(
            b"# mirrors\nServer = https://a.example/$repo/os/$arch\n"
        ));
        for bad in [
            "",
            "# comment",
            "Server = http://a/$repo/$arch",
            "Include = /tmp/list",
            "Server = https://a/$repo",
            "Server = https://a/$repo/$arch x",
        ] {
            assert!(!usable_syntax(bad.as_bytes()));
        }
    }
    #[test]
    fn v35_mirror_fallback_is_narrow() {
        assert!(transient("error: failed to retrieve mirrorstatus data: TimeoutError: The read operation timed out"));
        assert!(!transient("sudo: a password is required"));
        assert!(!transient("permission denied"));
        assert!(!transient(
            "failed to retrieve mirrorstatus data: certificate verify failed"
        ));
    }
}
