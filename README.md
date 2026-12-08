# Aurora

**A lightweight Linux update manager for Arch Linux and CachyOS.**

Aurora brings system updates, package management, dependency
analysis, resource monitoring, and desktop integration
together in a single graphical application.

> Development preview. Aurora is under active development.
> Production readiness and security isolation are not yet
> fully established.

## Features

- Unified update management
- Pacman and AUR integration
- Flatpak and Snap integration
- Intelligent dependency and conflict resolution
- Engine V2 dependency graph analysis
- Adaptive Resource Governor
- Configurable performance profiles
- CPU, memory, swap, and PSI monitoring
- Transaction progress and diagnostic logs
- Partial update result reporting
- Persistent manual authorization sessions
- System tray integration
- Wayland Quick Panel
- Repository and mirror management
- Configurable update automation

## Architecture

Aurora separates its graphical interface, background service,
dependency resolver, resource governor, and package workers.

| Component | Technology |
|-----------|------------|
| Graphical interface | Rust, egui, eframe |
| Background runtime | Rust |
| Dependency engine | Python, native package tools |
| Resource governor | Python, systemd, cgroups v2 |
| Desktop integration | D-Bus, KDE, Wayland |
| Authorization | Private PTY and sudo |

Package builds run without root privileges.

The current persistent authorization implementation is based
on sudo sessions, not a fully isolated privilege broker.

## Supported environments

Primary development and testing environment:

- CachyOS
- Arch Linux
- KDE Plasma
- Wayland
- x86_64 Linux

Other environments require additional testing.

## Building from source

A Rust toolchain, Python 3, and the necessary Linux graphics
and system development libraries are required.

```bash
cargo build --release --locked
```

The executable is normally produced at:

```text
target/release/aurora-updater
```

Building the executable alone does not install Aurora's
system integration, Engine V2 worker, or privileged helper.

A complete clean-system installation procedure is not yet
provided by this repository.

## Development and testing

```bash
cargo test --release --locked
cargo check --release --locked
python3 src/resource_governor.py --self-test
```

The V3.3 deployment was validated on CachyOS with:

- 84 Rust tests
- 54 Python tests across runtime components
- Live cgroup resource-control checks
- Live authorization-session checks

These results describe the validated development deployment,
not a guarantee of compatibility on every system.

## Performance roadmap

Aurora V3.4 is planned to focus on:

- Event-driven background processing
- Adaptive rendering
- Incremental log processing
- Reduced memory consumption
- Lower idle CPU usage
- A 100 MiB application-runtime memory target

External package builds are measured separately.

## Security

Aurora performs system maintenance operations.

Review SECURITY.md before testing privileged functionality.
Do not run the graphical application as root.

## Project status

Experimental development preview.

Maintained by DerNurLor.

## V3.4 development candidate

See [Runtime and recovery design](docs/RUNTIME-V34.md) for the new event-driven runtime, build environment adapter, diagnostic recovery and performance tools. The 100 MiB PSS target is not yet certified.

## V3.5 development candidate

See [V3.5 runtime, recovery and deployment](docs/RUNTIME-V35.md). The existing regression CI runs the extended test suite.
