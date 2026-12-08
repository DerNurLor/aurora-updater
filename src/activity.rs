//! Bounded, user-facing transaction history. No log or package inventory copies.
use crate::model::State;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Entry {
    pub attempt: i64,
    pub action: String,
    pub kind: String,
    pub summary: String,
    pub warning: String,
}
const LIMIT: usize = 12;

pub(crate) fn label(action: &str) -> &'static str {
    match action {
        "mirrors" => "Mirror optimization",
        "update" => "System updates",
        _ => "Previous operation",
    }
}

pub(crate) fn summary(kind: &str, detail: &str) -> String {
    if kind == "success" {
        return "Completed successfully".into();
    }
    if kind == "warning" {
        return "Completed with a warning".into();
    }
    let lower = detail.to_ascii_lowercase();
    let mut issues = Vec::new();
    for (needles, title) in [
        (
            &["unknown public key", "pgp", "signature"][..],
            "Signature verification",
        ),
        (
            &[
                "error[e0463]",
                "rust target unavailable",
                "can't find crate for `core`",
            ][..],
            "Rust build environment",
        ),
        (
            &[
                "unicode filename",
                "native encoding",
                "failed to create md5 hash for file",
            ][..],
            "Unicode build environment",
        ),
        (
            &["timed out", "timeout", "transient transport failure"][..],
            "Network unavailable",
        ),
        (
            &["conflict", "dependency unavailable", "deps not satisfied"][..],
            "Package dependencies",
        ),
        (
            &["java toolchain mismatch", "invalid source release"][..],
            "Java build environment",
        ),
    ] {
        if needles.iter().any(|needle| lower.contains(*needle)) {
            issues.push(title);
        }
    }
    let prefix = if kind == "partial" {
        "Completed with issues"
    } else {
        "Needs attention"
    };
    if issues.is_empty() {
        prefix.into()
    } else {
        format!("{prefix}: {}", issues.join(" · "))
    }
}

pub(crate) fn remember(state: &mut State, action: &str) {
    if state.last_attempt <= 0 || state.result_kind.is_empty() {
        return;
    }
    let entry = Entry {
        attempt: state.last_attempt,
        action: action.to_owned(),
        kind: state.result_kind.clone(),
        summary: summary(&state.result_kind, &state.last_result),
        warning: state.mirror_notice.chars().take(240).collect(),
    };
    state
        .history
        .retain(|e| e.attempt != entry.attempt || e.action != entry.action);
    state.history.insert(0, entry);
    state.history.truncate(LIMIT);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v35_summary_multiple_independent_errors() {
        let s = summary(
            "error",
            "PGP signatures could not be verified; Rust target unavailable",
        );
        assert!(s.contains("Signature verification") && s.contains("Rust build environment"));
    }
    #[test]
    fn v35_success_ignores_old_errors() {
        assert_eq!(summary("success", "PGP error"), "Completed successfully");
    }
    #[test]
    fn v35_history_is_bounded_and_idempotent() {
        let mut s = State {
            result_kind: "error".into(),
            ..State::default()
        };
        for n in 1..=20 {
            s.last_attempt = n;
            remember(&mut s, "update");
        }
        remember(&mut s, "update");
        assert_eq!(s.history.len(), 12);
        assert_eq!(s.history[0].attempt, 20);
        assert_eq!(s.history[11].attempt, 9);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FailureMemo {
    pub attempt: i64,
    pub targets: Vec<(String, String)>,
    pub category: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct RetryPermit {
    attempt: i64,
    issued: i64,
}

pub(crate) fn same_plan(
    memo: &FailureMemo,
    current: &[(String, String)],
    expected_count: usize,
) -> bool {
    !current.is_empty() && current.len() == expected_count && memo.targets.as_slice() == current
}

pub(crate) fn grant_retry(memo: &FailureMemo) -> std::io::Result<()> {
    if memo.attempt <= 0 || memo.targets.is_empty() || crate::desktop::exit_requested() {
        return Err(std::io::Error::other("No repeatable AUR failure"));
    }
    crate::model::write(
        "aur-retry-once.json",
        &RetryPermit {
            attempt: memo.attempt,
            issued: chrono::Local::now().timestamp(),
        },
    )
}
fn permit_valid(permit: &RetryPermit, attempt: i64, now: i64) -> bool {
    permit.attempt == attempt
        && attempt > 0
        && now
            .checked_sub(permit.issued)
            .is_some_and(|age| (0..=600).contains(&age))
}
pub(crate) fn take_retry(attempt: i64) -> bool {
    let p: RetryPermit = crate::model::read("aur-retry-once.json");
    // One-use permit: failure to consume it never authorizes a retry.
    std::fs::remove_file(crate::model::file("aur-retry-once.json")).is_ok()
        && permit_valid(&p, attempt, chrono::Local::now().timestamp())
}
pub(crate) fn retry_granted(attempt: i64) -> bool {
    permit_valid(
        &crate::model::read("aur-retry-once.json"),
        attempt,
        chrono::Local::now().timestamp(),
    )
}

#[cfg(test)]
mod permit_tests {
    use super::*;
    #[test]
    fn v35_plan_change_is_not_blocked() {
        let m = FailureMemo {
            targets: vec![("pkg".into(), "1-1".into())],
            ..FailureMemo::default()
        };
        assert!(same_plan(&m, &m.targets, 1));
        assert!(!same_plan(&m, &[("pkg".into(), "2-1".into())], 1));
        assert!(!same_plan(&m, &m.targets, 2));
        assert!(!same_plan(&m, &[], 0));
    }
    #[test]
    fn v35_retry_permit_is_bound_and_expires() {
        let p = RetryPermit {
            attempt: 100,
            issued: 200,
        };
        assert!(permit_valid(&p, 100, 800));
        assert!(!permit_valid(&p, 100, 801));
        assert!(!permit_valid(&p, 101, 300));
        assert!(!permit_valid(&p, 100, 199));
        assert!(!permit_valid(&RetryPermit::default(), 0, 1));
    }
}
