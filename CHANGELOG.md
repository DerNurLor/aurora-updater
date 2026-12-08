# Changelog

## Unreleased

### Planned

- V3.4 Lightweight Runtime
- Event-driven background services
- Incremental log processing
- Application memory and CPU profiling
- Reduced idle resource usage

## Development milestone V3.3

### Added

- Application-lifetime authorization controller
- Administrator session status
- Explicit session authorization and closure
- Shared authorization across manual transactions
- Additional runtime regression tests

### Fixed

- Partial-success classification for verified AUR updates
- Partial-result handling during transaction recovery

## Development milestone V3.2.1

- Transaction-scoped authentication manager
- Non-interactive authorized package commands
- Authorization refresh and cleanup

## Development milestone V3.2

- Adaptive Resource Governor
- Performance profiles
- Transaction supervision
- Resource telemetry
- Isolated package-worker scopes

## Development milestone V3.1

- Compact operation progress
- Improved Wayland Quick Panel
- Progress parser improvements

## Development milestone V2

- Dependency graph projection
- Conflict analysis
- Package-plan verification

## V3.4 development candidate

- Event-driven GUI/daemon wakeups and bounded incremental log reads.
- Per-makepkg distribution toolchain environment and exact JDK selection.
- Streaming error classification, bounded read-only RPC retries and reviewed PGP import tool.
- On-demand runtime resource profiler and regression CI.
- Production deployment and end-to-end resource targets remain unverified.

## V3.5 (development candidate)

- Compact Activity, bounded history, lazy log processing and optional diagnostics.
- Cancellable read-only source scans and immediate desktop Quit signal.
- Arch mirror fallback/cooldown; existing privileged helper unchanged.
- Explicit one-use AUR retry permit, verified signing subkey review.
- Separate safe candidate deployment and rollback.
