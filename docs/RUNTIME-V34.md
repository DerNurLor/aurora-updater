# V3.4 lightweight and resilient runtime (development candidate)

## Runtime

- Linux directory-level inotify wakes the GUI state reader and the daemon.
  Atomic replacement, event overflow, and unavailable inotify are handled by
  bounded fallback polling. Active recovery and shutdown polling remain intact.
- GUI idle pages no longer request periodic frames; Activity and Settings retain
  a five-second authorization refresh. Background operations retain bounded
  repaint intervals and normal interaction still triggers native egui frames.
- Log reads append new bytes to a 64 KiB window, resetting on rotation or
  truncation. Terminal cleanup still processes the bounded window. Existing
  virtualized package and log views are retained.
- GUI installed-package and update indexes are rebuilt only when their input
  changes. Idle tray refresh waits on state events and skips redundant state projection.
- The private PTY parent and lifetime IPC loop wake less frequently; sudo
  refresh cadence and authorization policy remain unchanged.
- Activity includes a manual GUI PSS measurement. The on-demand profiler
  includes the GUI, daemon, and persistent authorization processes, while
  reporting transaction scopes separately.

## Toolchains

Paru and Yay use a per-transaction makepkg adapter. The adapter uses the
system PATH and distribution Rust tools when present. It selects a unique,
exact `java-environment=N` build/check dependency from bounded static
`.SRCINFO` metadata when that JDK is already installed. No PKGBUILD is sourced
by the adapter. Ambiguous or absent metadata retains the distribution default.
The adapter preserves inherited ARG hints, GnuPG home, and authentication
variables. Existing makepkg configuration and PKGBUILD code may override
these choices. This is environment normalization, not sandboxing.

`python3 tools/validate_toolchains.py --require-i686` runs a disposable Rust
metadata compilation and prints installed Java versions. It does not install
or change toolchains.

## Recovery and integrity

Stream classification records bounded diagnostic categories for PGP, integrity,
transport, toolchain, storage, interrupted builds, and dependency failures.
Categories are evidence/hints, not proof of package-specific root causes.
Read-only AUR RPC requests have bounded curl retries; existing planner retry
and partial-result verification are retained. The next explicitly requested
transaction replans from the actual installed database. No automatic replay
of a modifying transaction is introduced.

`python3 tools/pgp_review.py public-key.asc FULL_PRIMARY_FINGERPRINT` reviews a
local public certificate in a temporary keyring. The expected full primary
fingerprint must first be verified independently with the upstream project.
`--import-key` additionally requires interactive confirmation. This never
changes ownertrust and does not replace normal source signature verification.
No automatic key downloads, unsigned source acceptance, or package-specific
exceptions are introduced.

## Test and measure

```sh
bash tools/run_regressions.sh
cargo test --release --locked
cargo check --release --locked
cargo build --release --locked
python3 tools/profile_runtime.py --seconds 30
```

Compare separate samples with the main window open, in tray mode, and during
an operation. A 100 MiB combined application PSS budget and 0.1% of one core
at idle are targets, not demonstrated limits. PSS does not include separate
GPU allocations. Short-lived or inaccessible processes may be missed; the
profiler reports incomplete readings and observed lower bounds. Build workers
must not be constrained to 100 MiB. No hard runtime memory cap is applied.

The persistent authorization policy, Engine V2, privileged helper, and
transaction lock model are unchanged. Strict root broker isolation, full
sandboxed AUR builds, automatic verified upstream-key discovery, automatic
retry of source downloads inside makepkg, complete lazy loading and runtime
end-to-end performance certification are not implemented by this candidate.

### UTF-8 build environment

Package builds use the C.UTF-8 locale to preserve Unicode
filenames while retaining predictable English diagnostics.
The parent package-manager locale and the user's global
locale settings are not modified.
