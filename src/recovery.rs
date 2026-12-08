//! Diagnostic-only classification. Never replays a modifying transaction.
#[derive(Default)]
pub(super) struct Findings {
    flags: u16,
}
const RULES: &[(&str,&[&str],&str)] = &[
    ("PGP key unavailable", &["unknown public key", "no public key", "no_pubkey"], "Verify full upstream primary fingerprint and review/import the corresponding public key; then verify the source again."),
    ("Signature or integrity failure", &["bad signature", "pgp signatures could not be verified", "invalid signature", "checksum failed", "did not pass the validity check", "badsig", "revkeysig", "expkeysig"], "Keep signature/checksum verification enabled. Check upstream signature, key expiry and source contents."),
    ("Rust target unavailable", &["error[e0463]", "can't find crate for `core`", "can't find crate for `std`"], "Compare rustc sysroot, target libraries and distribution Rust versions. Do not change global Rustup."),
    ("Java toolchain mismatch", &["unsupported class file major version", "invalid source release", "release version", "no matching toolchains", "cannot find a java installation"], "Review declared Java build dependencies and the selected JDK."),
    ("Transient transport failure", &["returned error: 429", "returned error: 502", "returned error: 503", "returned error: 504", "http 429", "http 503", "could not resolve host", "connection timed out", "connection reset by peer"], "Retry read-only downloads later; never replay an entire installation automatically."),
    ("Storage exhausted", &["no space left on device", "disk quota exceeded"], "Free space in build/cache directories after reviewing their contents."),
    ("Build interrupted", &["killed signal", "terminated signal", "signal: 9", "signal: 15", "out of memory", "cannot allocate memory"], "Inspect ARG, kernel/systemd logs and memory pressure; a signal alone does not establish OOM."),
    ("Dependency unavailable", &["could not resolve all dependencies", "missing dependencies", "dependency not found", "unresolvable package conflicts", "failed to prepare transaction"], "Replan against actual installed versions; defer dependent packages until prerequisites are available."),
    ("Unicode filename access", &["failed to create md5 hash for file", "malformed input or input contains unmappable characters"], "Verify native filesystem encoding and UTF-8 build locale; inspect the source filename before retrying."),
    ("Compiler/build failure", &["fatal error:", "cmake error", "undefined reference", "could not compile", "failed to run custom build command", "build failed"], "Review the earliest compiler diagnostic rather than only the final helper exit code."),
];
impl Findings {
    pub(super) fn observe(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line).to_ascii_lowercase();
        for (i, (_, needles, _)) in RULES.iter().enumerate() {
            if needles.iter().any(|needle| line.contains(*needle)) {
                self.flags |= 1 << i;
            }
        }
    }
    pub(super) fn summary(&self) -> String {
        RULES
            .iter()
            .enumerate()
            .filter(|(i, _)| self.flags & (1 << *i) != 0)
            .map(|(_, (title, _, hint))| format!("[RECOVERY] {title}: {hint}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v34_classifies_primary_and_cascade() {
        let mut f = Findings::default();
        f.observe(b"error[E0463]: can't find crate for `core`");
        f.observe(b"==> ERROR: Could not resolve all dependencies.");
        assert!(f.summary().contains("Rust target unavailable"));
        assert!(f.summary().contains("Dependency unavailable"));
    }
    #[test]
    fn v34_signature_never_bypassed() {
        let mut f = Findings::default();
        f.observe(b"unknown public key 0123456789ABCDEF");
        f.observe(b"PGP signatures could not be verified");
        assert!(f.summary().contains("PGP key unavailable"));
        assert!(f
            .summary()
            .contains("Keep signature/checksum verification enabled"));
    }
    #[test]
    fn v34_no_false_oom_claim() {
        let mut f = Findings::default();
        f.observe(b"fatal error: Terminated signal terminated program cc1plus");
        assert!(f.summary().contains("does not establish OOM"));
    }
}
