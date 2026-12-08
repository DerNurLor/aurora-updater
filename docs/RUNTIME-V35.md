# Aurora V3.5 — development candidate

## Activity
The active operation is separate from completed history. The latest result is shown
as a short status, with up to 12 bounded entries; older entries and technical
reports are collapsed. Unknown ETA is not rendered as an estimate. The log still
shows the existing bounded tail and full log files remain accessible in the log
folder. When Activity is not selected, the GUI stops formatting log updates and
releases its displayed log buffer. No new background service is installed.

## Shutdown
Quit writes the existing exit marker and immediately signals the GUI and panel.
The GUI does not interrupt its own active administrator/settings operations.
Unstarted queue requests are discarded under the operation lock. Only source
scan threads use cancellable process groups; interrupted scans keep the previous
source and installed inventory snapshot. Installer commands, privileged mirror
ranking and package reconciliation retain their existing non-cancellable safety
boundary. A pending administrator prompt may still need to be cancelled by the
user. The service logs request and final authorization-close timestamps.

## Mirrors
Existing `mirror_before` remains opt-in. Non-explicit ranking skips a recent
(less than seven days old) valid HTTPS Arch list. An explicit rank request bypasses
freshness and cooldown. A recognized Mirror Status API network failure can be
reported as a warning only when the previous valid list remains byte-identical.
The next full Pacman operation must still succeed normally. A one-hour cooldown
prevents repeated automatic attempts after this particular failure. The CachyOS
provider is independent; it is not given an Arch fallback on unknown failure.
No list is written directly by this module; the existing root helper retains
its validation and atomic replacement path. List syntax is not proof of health.
The privileged Reflector invocation's existing timeout is not changed. A complete
metadata cache, parallel probing, and cancellation of privileged ranking are
future work requiring a separately reviewed root-helper protocol.

## AUR recovery
The existing Engine V2 verification is retained. After a failed installation
with a verified set of pending targets, the candidate stores their expected
versions and a bounded error category. An identical next accepted plan is paused
until the user explicitly selects **Allow one retry** in Activity. The permit
expires after ten minutes and is consumed once. A changed target version/plan
is re-evaluated normally. The guard does not guess whether a particular error is
permanent; it is a manual safety checkpoint. It does not automatically replay
packages, install dependencies, bypass PGP checks, or change global toolchains.
The normal update confirmation is still required; an approved retry may follow
other enabled update sources, so read the update plan.

## PGP review
`tools/pgp_review.py` accepts a public certificate and independently verified
full primary fingerprint. Optional `--signature` and `--archive` verify a cached
source in a disposable keyring; `--signer-id` additionally checks the signer ID
from the build error against the verified signing fingerprint. An ID is not a
trust anchor. Invalid, expired, revoked or ambiguous signatures are rejected.
No automated keyserver trust or ownertrust change. Import remains explicitly
confirmed, and normal makepkg verification must still pass afterward.

```sh
python3 tools/pgp_review.py PUBLIC_KEY_FILE FULL_PRIMARY_FINGERPRINT \
  --signature SOURCE.asc --archive SOURCE --signer-id SIGNING_KEY_ID
```

## Candidate build and deployment
The migration checks the exact V3.4.1 Git base, applies changes in a detached
worktree, runs the preserved Python and Rust test suites, builds a release binary,
and creates `develop/v3.5` only after successful validation. `main` and
`develop/v3.4` are untouched; no remote push or live package update is performed.
Use the exact `Deployment command` printed at the end of the report. The deploy
manager accepts only a previously verified installed baseline and a candidate
with a matching local Git commit and binary digest. It requests normal shutdown,
then refuses to replace files if the service, transaction scopes, processes or
locks remain active. It backs up sources and binary and can roll back on error.
For explicit rollback use `--rollback BACKUP_PATH` with the printed backup.
A power loss can interrupt a multi-file deployment; the backup manifest supports
manual recovery only if live files match known old/new checksums. No package
rollback is implied. Measure PSS/CPU with the existing on-demand profiler after
launching, and verify real AUR operations and Quit timing. There is no promise
that the 100 MiB or 2-second targets are already met.
