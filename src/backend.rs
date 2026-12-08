use crate::model::*;
use chrono::Local;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

const ROOT_HELPER: &str = "/usr/local/libexec/aurora-update";

#[derive(Debug)]
struct Output {
    code: i32,
    stdout: String,
    stderr: String,
}

fn capture(program: &str, args: &[&str], timeout: u64) -> Result<Output, String> {
    let mut command = Command::new("/usr/bin/timeout");
    command
        .arg("--kill-after=5s")
        .arg(format!("{timeout}s"))
        .arg(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    let output = crate::shutdown::output(&mut command).map_err(|e| format!("{program}: {e}"))?;

    Ok(Output {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn limited_error(text: &str) -> String {
    text.chars().take(1000).collect()
}

fn source(
    name: &str,
    program: &str,
    args: &[&str],
    automatic: bool,
    empty_codes: &[i32],
) -> Source {
    let mut result = Source {
        name: name.into(),
        automatic,
        ..Default::default()
    };

    match capture(program, args, 120) {
        Ok(o) if o.code == 0 => {
            result.items = lines(&o.stdout);
        }
        Ok(o) if empty_codes.contains(&o.code) && o.stdout.trim().is_empty() => {}
        Ok(o) => {
            result.error = format!(
                "Exit {}: {}",
                o.code,
                limited_error(&format!("{} {}", o.stderr, o.stdout))
            );
        }
        Err(e) => result.error = e,
    }

    result
}

fn unavailable(name: &str, tool: &str) -> Source {
    Source {
        name: name.into(),
        error: format!("Required tool not found: {tool}"),
        ..Default::default()
    }
}

pub fn aur_helper() -> Option<&'static str> {
    ["paru", "yay"].into_iter().find(|p| exists(p))
}

fn flatpak_check(scope: &str, name: &str) -> Source {
    if !exists("flatpak") {
        return unavailable(name, "flatpak");
    }

    let mut result = Source {
        name: name.into(),
        automatic: true,
        ..Default::default()
    };

    let remotes = match capture("flatpak", &[scope, "remotes", "--columns=name"], 30) {
        Ok(o) if o.code == 0 => lines(&o.stdout),
        Ok(o) => {
            result.error = limited_error(&o.stderr);
            return result;
        }
        Err(e) => {
            result.error = e;
            return result;
        }
    };

    for remote in remotes {
        if remote.starts_with('-') {
            continue;
        }

        let s = source(
            name,
            "flatpak",
            &[
                scope,
                "remote-ls",
                "--updates",
                "--columns=application,branch",
                &remote,
            ],
            true,
            &[],
        );

        result.items.extend(s.items);

        if !s.error.is_empty() {
            result.error.push_str(&format!("{remote}: {} ", s.error));
        }
    }

    result.items.sort();
    result.items.dedup();

    result
}

fn github_check(repos: &str) -> Source {
    let mut result = Source {
        name: "GitHub releases".into(),
        ..Default::default()
    };

    if !exists("curl") {
        return unavailable("GitHub releases", "curl");
    }

    for repo in repos.split_whitespace().take(25) {
        if !valid_repo(repo) {
            continue;
        }

        let url = format!("https://api.github.com/repos/{repo}/releases/latest");

        match capture(
            "curl",
            &[
                "--fail",
                "--silent",
                "--show-error",
                "--max-time",
                "15",
                "--header",
                "Accept: application/vnd.github+json",
                "--user-agent",
                "Aurora-Updater/0.1",
                &url,
            ],
            20,
        ) {
            Ok(o) if o.code == 0 => match serde_json::from_str::<serde_json::Value>(&o.stdout) {
                Ok(v) => {
                    let tag = v["tag_name"].as_str().unwrap_or("unknown");
                    result.items.push(format!("{repo} — {tag}"));
                }
                Err(e) => result.error.push_str(&format!("{repo}: {e}\n")),
            },
            Ok(o) => {
                result
                    .error
                    .push_str(&format!("{repo}: {}\n", limited_error(&o.stderr)));
            }
            Err(e) => result.error.push_str(&format!("{repo}: {e}\n")),
        }
    }

    result
}

fn system_information() -> String {
    let mut output = String::new();

    let commands: &[(&str, &str, &[&str])] = &[
        ("System", "uname", &["-a"]),
        ("Distribution", "cat", &["/etc/os-release"]),
        ("Processor", "lscpu", &[]),
        ("Memory", "free", &["-h"]),
        (
            "Storage",
            "lsblk",
            &["-o", "NAME,SIZE,TYPE,FSTYPE,MOUNTPOINTS"],
        ),
        ("Filesystem", "df", &["-h", "/"]),
        ("PCI and drivers", "lspci", &["-k"]),
        ("Uptime", "uptime", &["-p"]),
        ("Repositories", "pacman-conf", &["--repo-list"]),
        (
            "Flatpak user remotes",
            "flatpak",
            &["--user", "remotes", "--columns=name,url"],
        ),
        (
            "Flatpak system remotes",
            "flatpak",
            &["--system", "remotes", "--columns=name,url"],
        ),
        ("Failed services", "systemctl", &["--failed", "--no-pager"]),
    ];

    for (title, command, args) in commands {
        output.push_str(&format!("\n=== {title} ===\n"));

        match capture(command, args, 10) {
            Ok(o) if o.code == 0 => output.push_str(&o.stdout),
            Ok(o) => output.push_str(&limited_error(&o.stderr)),
            Err(e) => output.push_str(&e),
        }
    }

    output
}

fn is_kernel(name: &str) -> bool {
    matches!(name, "linux" | "linux-lts" | "linux-zen" | "linux-hardened")
        || (name.starts_with("linux-cachyos")
            && !["headers", "docs", "nvidia", "zfs", "firmware", "virtualbox"]
                .iter()
                .any(|part| name.contains(part)))
}

fn is_driver(name: &str) -> bool {
    name.starts_with("nvidia")
        || name.starts_with("xf86-video-")
        || name.starts_with("vulkan-")
        || name.starts_with("linux-firmware")
        || name.starts_with("lib32-nvidia")
        || name.starts_with("lib32-vulkan")
        || matches!(
            name,
            "mesa" | "lib32-mesa" | "amd-ucode" | "intel-ucode" | "intel-media-driver"
        )
}

fn candidates() -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut kernels = Vec::new();
    let mut drivers = Vec::new();
    let mut installed = Vec::new();

    if let Ok(o) = capture("pacman", &["-Sl"], 30) {
        for line in o.stdout.lines() {
            let mut fields = line.split_whitespace();
            let repo = fields.next().unwrap_or("");
            let name = fields.next().unwrap_or("");
            let version = fields.next().unwrap_or("");

            if name.is_empty() {
                continue;
            }

            let entry = format!("{name}  |  {version}  |  {repo}");

            if is_kernel(name) {
                kernels.push(entry.clone());
            }

            if is_driver(name) {
                drivers.push(entry);
            }
        }
    }

    if let Ok(o) = capture("pacman", &["-Qq"], 20) {
        installed = lines(&o.stdout);
    }

    kernels.sort();
    kernels.dedup();
    drivers.sort();
    drivers.dedup();

    (kernels, drivers, installed)
}

pub fn scan(cfg: &Config, state: &mut State) {
    state.busy = true;
    state.status = "Checking sources...".into();
    let _ = write("state.json", state);

    let mut workers = Vec::new();

    if cfg.pacman {
        workers.push(crate::shutdown::scan_worker(|| {
            if exists("checkupdates") {
                source("Pacman / Arch / CachyOS", "checkupdates", &[], true, &[2])
            } else {
                unavailable("Pacman", "pacman-contrib")
            }
        }));
    }

    if cfg.aur {
        let helper = aur_helper_for(cfg);

        workers.push(crate::shutdown::scan_worker(move || match helper {
            Some(helper) => aur_resolver::scan_source(helper),

            None => unavailable("AUR", "selected paru or yay helper"),
        }));
    }

    if cfg.flatpak_user {
        workers.push(crate::shutdown::scan_worker(|| {
            flatpak_check("--user", "Flatpak / User")
        }));
    }

    if cfg.flatpak_system {
        workers.push(crate::shutdown::scan_worker(|| {
            flatpak_check("--system", "Flatpak / System")
        }));
    }

    if cfg.snap {
        workers.push(crate::shutdown::scan_worker(|| {
            let mut s = source("Snap", "snap", &["refresh", "--list"], true, &[]);

            s.items
                .retain(|line| !line.starts_with("Name ") && !line.starts_with("All snaps"));

            s
        }));
    }

    if !cfg.github.trim().is_empty() {
        let repos = cfg.github.clone();
        workers.push(crate::shutdown::scan_worker(move || github_check(&repos)));
    }

    let hardware = crate::shutdown::scan_worker(system_information);
    let packages = crate::shutdown::scan_worker(candidates);

    let sources = workers
        .into_iter()
        .map(|worker| {
            worker.join().unwrap_or_else(|_| Source {
                name: "Worker".into(),
                error: "Worker failed".into(),
                ..Default::default()
            })
        })
        .collect();

    let info = hardware.join();
    let inventory = packages.join();
    if crate::desktop::exit_requested() {
        // Discard incomplete snapshots; preserve last verified source and inventory information.
        state.busy = false;
        state.status = "Ready".into();
        let _ = write("state.json", state);
        eprintln!("Aurora: source discovery cancelled for shutdown");
        return;
    }
    state.sources = sources;
    if let Ok(info) = info {
        state.hardware = info;
    }
    if let Ok((kernels, drivers, installed)) = inventory {
        state.kernels = kernels;
        state.drivers = drivers;
        state.installed = installed;
    }

    state.checked_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    state.busy = false;
    state.status = "Ready".into();

    let _ = write("state.json", state);
}

fn append_log(text: &str) {
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file("updates.log"))
    {
        let _ = writeln!(f, "{text}");
    }
}

fn rotate_log() {
    let path = file("updates.log");

    if fs::metadata(&path)
        .map(|m| m.len() > 10 * 1024 * 1024)
        .unwrap_or(false)
    {
        let _ = fs::rename(path, file("updates.previous.log"));
    }
}

fn execute(state: &mut State, title: &str, program: &str, args: &[String]) -> Result<(), String> {
    resource::phase(state, title)?;
    state.status = title.into();
    let _ = write("state.json", state);

    append_log(&format!(
        "\n[{}] {}",
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        title
    ));

    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file("updates.log"))
        .map_err(|e| e.to_string())?;

    let err = log.try_clone().map_err(|e| e.to_string())?;

    let mut progress_log = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(file("progress.log"))
        .map_err(|e| e.to_string())?;

    writeln!(
        progress_log,
        "AURORA_OPERATION {} {}",
        state.last_attempt, title,
    )
    .map_err(|e| e.to_string())?;

    drop(progress_log);

    let targets = if title.starts_with("AUR —") {
        args.iter()
            .position(|v| v == "--")
            .map(|i| args[i + 1..].to_vec())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let tracker = Arc::new(Mutex::new(ProgressWriter::new(
        state.last_attempt,
        title,
        targets,
    )));
    let progress_out = OpenOptions::new()
        .append(true)
        .open(file("progress.log"))
        .map_err(|e| e.to_string())?;

    let progress_err = progress_out.try_clone().map_err(|e| e.to_string())?;

    // Always drain child output, including during disk errors.
    // Never terminate an active package transaction.
    let mut child = resource::command(state, title, program, args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;

    let stdout = child.stdout.take().expect("stdout configured as a pipe");

    let stderr = child.stderr.take().expect("stderr configured as a pipe");

    let tracker_out = Arc::clone(&tracker);
    let tracker_err = Arc::clone(&tracker);
    let reader_out = thread::spawn(move || {
        pump_output(stdout, log, progress_out, tracker_out);
    });

    let reader_err = thread::spawn(move || {
        pump_output(stderr, err, progress_err, tracker_err);
    });

    let status = child.wait().map_err(|e| format!("{program}: {e}"));

    let _ = reader_out.join();
    let _ = reader_err.join();
    if let Ok(mut writer) = tracker.lock() {
        writer.progress.finish_stream();
        writer.publish();
    }

    let status = status?;

    if status.success() {
        append_log("[OK]");
        Ok(())
    } else {
        let mut error = aur_resolver::command_error(title, &status.to_string());
        if title.starts_with("AUR —") {
            if let Ok(writer) = tracker.lock() {
                let summary = writer.findings.summary();
                if !summary.is_empty() {
                    append_log(&summary);
                    error.push('\n');
                    error.push_str(&summary);
                }
            }
        }
        Err(error)
    }
}

fn root(
    state: &mut State,
    title: &str,
    action: &str,
    args: &[String],
    automatic: bool,
) -> Result<(), String> {
    if !crate::admin::ready() {
        return Err("Administrator setup required. Open Aurora administrator settings.".into());
    }

    let mut command = Vec::new();

    if !automatic && !resource::auth_session_active() {
        return Err("Manual transaction authorization session unavailable".into());
    }
    command.push("-n".into());
    if automatic {
        command.push("-k".into());
    }
    command.push("--".into());
    let program = "/usr/bin/sudo";
    command.push(ROOT_HELPER.into());
    command.push(action.into());
    command.extend(args.iter().cloned());

    execute(state, title, program, &command)
}

#[path = "mirror_policy.rs"]
mod mirror_policy;

fn mirrors(cfg: &Config, state: &mut State, automatic: bool, explicit: bool) -> Result<(), String> {
    let path = Path::new(mirror_policy::ARCH_LIST);
    let before = mirror_policy::snapshot(path).ok();
    // Automatic optimization is opt-in via the existing mirror_before setting.
    // Do not repeatedly rank a recently updated, syntactically valid Arch list.
    let policy = mirror_policy::decision(
        explicit,
        before.is_some(),
        mirror_policy::recent(path, std::time::SystemTime::now()),
        state.mirror_retry_after,
        Local::now().timestamp(),
    );
    if policy == mirror_policy::Decision::Recent {
        append_log("[MIRRORS] Arch mirror list is recent; optimization skipped");
    } else if policy == mirror_policy::Decision::Cooldown {
        state.mirror_notice = "Mirror optimization temporarily deferred after a network failure; existing Arch list retained.".into();
        append_log(&format!("[WARNING] {}", state.mirror_notice));
    } else {
        if !exists("reflector") {
            return Err("Reflector not installed".into());
        }
        let args = vec![
            cfg.countries.clone(),
            cfg.mirror_sort.clone(),
            cfg.mirror_latest.to_string(),
            cfg.mirror_count.to_string(),
            cfg.mirror_age.to_string(),
        ];
        if let Err(e) = root(state, "Ranking Arch mirrors", "mirrors", &args, automatic) {
            let preserved = before
                .as_ref()
                .is_some_and(|old| mirror_policy::snapshot(path).ok().as_ref() == Some(old));
            if !mirror_policy::transient(&e) || !preserved {
                return Err(e);
            }
            state.mirror_retry_after = Local::now().timestamp() + 3600;
            state.mirror_notice = "Mirror status service temporarily unavailable; existing Arch mirror list preserved. Connectivity will be checked by the next package operation.".into();
            append_log(&format!("[WARNING] {}\n{e}", state.mirror_notice));
            let _ = write("state.json", state);
        } else {
            state.mirror_retry_after = 0;
        }
    }
    if cfg.cachy_mirrors && exists("cachyos-rate-mirrors") {
        // Separate provider. No Arch fallback is applied to an unknown CachyOS failure.
        let fresh = [
            "/etc/pacman.d/cachyos-mirrorlist",
            "/etc/pacman.d/cachyos-v3-mirrorlist",
            "/etc/pacman.d/cachyos-v4-mirrorlist",
        ]
        .iter()
        .all(|name| {
            let path = Path::new(name);
            mirror_policy::snapshot(path).is_ok()
                && mirror_policy::recent(path, std::time::SystemTime::now())
        });
        if explicit || !fresh {
            root(state, "Ranking CachyOS mirrors", "cachy", &[], automatic)?;
        } else {
            append_log("[MIRRORS] CachyOS mirror list is recent; optimization skipped");
        }
    }
    Ok(())
}

fn update(cfg: &Config, state: &mut State, automatic: bool) -> Result<(), String> {
    validate(cfg)?;

    let supported =
        cfg.pacman || cfg.flatpak_user || cfg.flatpak_system || cfg.snap || (!automatic && cfg.aur);

    if !supported {
        return Err("No supported installation sources selected".into());
    }

    if !automatic && cfg.aur && aur_helper_for(cfg).is_none() {
        return Err("Selected AUR helper is unavailable".into());
    }

    if automatic && !cfg.auto_authorized {
        return Err("Automatic updates are not authorized".into());
    }

    if cfg.pacman {
        if Path::new("/var/lib/pacman/db.lck").exists() {
            return Err("Pacman is locked by another transaction".into());
        }

        if cfg.mirror_before {
            mirrors(cfg, state, automatic, false)?;
        }

        let packages = if automatic {
            Vec::new()
        } else {
            package_list(&cfg.packages)?
        };

        root(state, "Full system upgrade", "update", &packages, automatic)?;

        if automatic && !cfg.packages.trim().is_empty() {
            append_log("Queued new packages require a manual authorized upgrade.");
        }
    }

    if cfg.flatpak_user {
        execute(
            state,
            "Updating user Flatpaks",
            "flatpak",
            &[
                "--user".into(),
                "update".into(),
                "--noninteractive".into(),
                "--assumeyes".into(),
            ],
        )?;
    }

    if cfg.flatpak_system {
        root(state, "Updating system Flatpaks", "flatpak", &[], automatic)?;
    }

    if cfg.snap {
        root(state, "Updating Snap packages", "snap", &[], automatic)?;
    }

    if cfg.aur && !automatic {
        run_aur(cfg, state)?;
    }

    Ok(())
}

pub fn run_job(cfg: &Config, state: &mut State, action: &str, automatic: bool) {
    if state.busy {
        append_log("[ARG] Refusing new work while previous state is busy");
        return;
    }
    if let Err(e) = resource::scope_idle() {
        state.result_kind = "error".into();
        state.last_result = e;
        let _ = resource::save_state(state);
        return;
    }

    rotate_log();

    if state.history.is_empty() && !state.last_result.is_empty() {
        crate::activity::remember(state, "previous");
    }
    state.result_kind.clear();
    state.last_result.clear();
    state.mirror_notice.clear();
    state.active_action = action.to_owned();

    state.aur_report.clear();

    state.status = "Preparing transaction".into();
    state.last_attempt = Local::now().timestamp();
    if let Err(e) = resource::begin(state, action) {
        state.result_kind = "error".into();
        state.last_result = format!("Cannot initialize transaction journal: {e}");
        state.status = "Ready".into();
        let _ = resource::save_state(state);
        return;
    }
    state.busy = true;
    if let Err(e) = resource::save_state(state) {
        append_log(&format!("[ERROR] Cannot persist transaction start: {e}"));
        return;
    }

    let result = if action == "mirrors" {
        validate(cfg).and_then(|_| mirrors(cfg, state, automatic, true))
    } else {
        update(cfg, state, automatic)
    };

    if let Err(e) = resource::scope_idle() {
        append_log(&format!("[ARG] {e}"));
        state.status = "Waiting for transaction scope".into();
        let _ = resource::save_state(state);
        return;
    }
    state.busy = false;

    match result {
        Ok(()) => {
            state.result_kind = "success".into();
            state.last_result = "Completed successfully".into();
            if !state.mirror_notice.is_empty() {
                state.result_kind = "warning".into();
                state.last_result = format!("Completed with warning: {}", state.mirror_notice);
            }

            if action == "update" {
                state.updated_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            }
        }
        Err(e) => {
            append_log(&format!("[ERROR] {e}"));

            state.result_kind = if e.starts_with("AUR partial:") {
                "partial".into()
            } else {
                "error".into()
            };

            state.last_result = e;
        }
    }

    state.status = "Ready".into();
    if let Err(e) = resource::close(state) {
        append_log(&format!("[ERROR] Reconciliation journal: {e}"));
        // Retry read-only reconciliation on next daemon recovery; do not mark the operation clean.
        state.busy = true;
        state.status = "Reconciliation pending".into();
        let _ = resource::save_state(state);
        return;
    }
    crate::activity::remember(state, action);
    state.active_action.clear();
    if let Err(e) = resource::save_state(state) {
        append_log(&format!("[ERROR] Cannot persist final state: {e}"));
        return;
    }

    if exists("notify-send") {
        if let Ok(mut child) = Command::new("notify-send")
            .arg("-u")
            .arg(
                if matches!(state.result_kind.as_str(), "success" | "warning") {
                    "normal"
                } else {
                    "critical"
                },
            )
            .arg("Aurora Update")
            .arg(&state.last_result)
            .spawn()
        {
            let _ = child.wait();
        }
    }
}

pub fn launch_terminal(program: &str, args: &[&str]) -> Result<(), String> {
    let terminals: &[(&str, &[&str])] = &[
        ("konsole", &["-e"]),
        ("kitty", &[]),
        ("foot", &[]),
        ("alacritty", &["-e"]),
        ("gnome-terminal", &["--"]),
        ("xfce4-terminal", &["-x"]),
        ("xterm", &["-e"]),
    ];

    for (terminal, prefix) in terminals {
        if exists(terminal) {
            let mut child = Command::new(terminal)
                .args(*prefix)
                .arg(program)
                .args(args)
                .spawn()
                .map_err(|e| e.to_string())?;

            thread::spawn(move || {
                let _ = child.wait();
            });

            return Ok(());
        }
    }

    Err("No supported terminal found".into())
}

// One authoritative progress snapshot, with independent framing for stdout and stderr.
// A logging failure must never interrupt the child transaction.
struct ProgressWriter {
    findings: recovery::Findings,
    progress: crate::transfer::Progress,
    started: Instant,
    failed: bool,
}

impl ProgressWriter {
    fn new(attempt: i64, title: &str, targets: Vec<String>) -> Self {
        let mut writer = Self {
            findings: recovery::Findings::default(),
            progress: crate::transfer::Progress::start(attempt, title, targets),
            started: Instant::now(),
            failed: false,
        };
        writer.publish();
        writer
    }
    fn publish(&mut self) {
        match write("transaction-progress.json", &self.progress) {
            Ok(()) => self.failed = false,
            Err(e) if !self.failed => {
                eprintln!("Transaction snapshot: {e}");
                self.failed = true;
            }
            Err(_) => {}
        }
    }
    fn observe(&mut self, line: &[u8]) {
        self.findings.observe(line);
        let elapsed = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.progress
            .observe_at(&String::from_utf8_lossy(line), elapsed);
    }
}

#[derive(Default)]
struct LineFramer {
    pending: Vec<u8>,
    dropping: bool,
}
impl LineFramer {
    fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(&[u8])) {
        for &b in bytes {
            if b == b'\r' || b == b'\n' {
                if !self.dropping && !self.pending.is_empty() {
                    emit(&self.pending);
                }
                self.pending.clear();
                self.dropping = false;
            } else if !self.dropping {
                if self.pending.len() < 64 * 1024 {
                    self.pending.push(b);
                } else {
                    self.pending.clear();
                    self.dropping = true;
                }
            }
        }
    }
    fn finish(&mut self, mut emit: impl FnMut(&[u8])) {
        if !self.dropping && !self.pending.is_empty() {
            emit(&self.pending);
        }
        self.pending.clear();
        self.dropping = false;
    }
}

fn pump_output(
    mut source: impl Read,
    mut history: File,
    mut progress: File,
    tracker: Arc<Mutex<ProgressWriter>>,
) {
    let mut buffer = [0u8; 8192];

    let mut history_failed = false;
    let mut progress_failed = false;
    let mut framer = LineFramer::default();
    loop {
        match source.read(&mut buffer) {
            Ok(0) => break,

            Ok(length) => {
                if !history_failed {
                    if let Err(e) = history.write_all(&buffer[..length]) {
                        eprintln!("History logging failed: {e}");
                        history_failed = true;
                    }
                }

                if !progress_failed {
                    if let Err(e) = progress.write_all(&buffer[..length]) {
                        eprintln!("Progress logging failed: {e}");
                        progress_failed = true;
                    }
                }
                if let Ok(mut writer) = tracker.lock() {
                    let previous = writer.progress.clone();
                    framer.push(&buffer[..length], |line| writer.observe(line));
                    // Publish changes only, and before the next blocking read.
                    if writer.progress != previous || writer.failed {
                        writer.publish();
                    }
                }
            }

            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }

            Err(e) => {
                eprintln!("Reading child output failed: {e}");
                break;
            }
        }
    }
    if let Ok(mut writer) = tracker.lock() {
        framer.finish(|line| writer.observe(line));
        writer.publish();
    }
}

#[cfg(test)]
mod progress_stream_regression {
    use super::*;
    #[test]
    fn fragments_and_crlf() {
        let mut f = LineFramer::default();
        let mut lines = Vec::new();
        f.push(b"first\rsec", |v| lines.push(v.to_vec()));
        f.push(b"ond\r\nthird", |v| lines.push(v.to_vec()));
        f.finish(|v| lines.push(v.to_vec()));
        assert_eq!(
            lines,
            vec![b"first".to_vec(), b"second".to_vec(), b"third".to_vec()]
        );
    }
    #[test]
    fn oversize_line_dropped_without_poisoning_next() {
        let mut f = LineFramer::default();
        let mut lines = Vec::new();
        f.push(&vec![b'x'; 65537], |v| lines.push(v.to_vec()));
        f.push(b"\nvalid\n", |v| lines.push(v.to_vec()));
        assert_eq!(lines, vec![b"valid".to_vec()]);
    }
}

pub fn progress_tail() -> String {
    let Ok(mut f) = File::open(file("progress.log")) else {
        return String::new();
    };

    // Preserve the transaction identity and download-mode marker
    // even after the active output grows beyond the tail window.
    let mut header = vec![0u8; 8192];

    let length = f.read(&mut header).unwrap_or(0);

    header.truncate(length);

    let header = String::from_utf8_lossy(&header);

    let mut metadata = String::new();

    for line in header.lines().take(100) {
        if line.starts_with("AURORA_OPERATION ") || line.starts_with("AURORA_DOWNLOAD_MODE ") {
            metadata.push_str(line);
            metadata.push('\n');
        }
    }

    let length = f.metadata().map(|m| m.len()).unwrap_or(0);

    const MAX_TAIL: u64 = 512 * 1024;

    let start = length.saturating_sub(MAX_TAIL);

    let _ = f.seek(SeekFrom::Start(start));

    let mut bytes = Vec::new();

    let _ = f.take(MAX_TAIL).read_to_end(&mut bytes);

    metadata.push_str(&String::from_utf8_lossy(&bytes));

    metadata
}

pub fn aur_helper_for(cfg: &Config) -> Option<&'static str> {
    match cfg.aur_backend.as_str() {
        "paru" if exists("paru") => Some("paru"),
        "yay" if exists("yay") => Some("yay"),
        "auto" => aur_helper(),
        _ => None,
    }
}

fn run_aur(cfg: &Config, state: &mut State) -> Result<(), String> {
    if !resource::auth_session_active() {
        return Err("AUR requires a manual transaction authorization session".into());
    }
    let helper = aur_helper_for(cfg).ok_or("Selected AUR helper is unavailable")?;

    state.status = "AUR — checking system dependencies".into();

    let _ = write("state.json", state);

    // Prevent an AUR-only transaction on an outdated
    // system if the user has deselected Pacman updates.
    if !cfg.pacman {
        aur_resolver::require_current_system()?;
    }

    // AURORA_HEADLESS_AUR_V1
    //
    // The existing transaction locks are retained by
    // the manual worker throughout the complete update.
    //
    // Run as the normal user. Never run makepkg as root.

    let title = format!("AUR — downloading and building ({helper})");

    let mut selection = aur_resolver::prepare(state, helper)?;

    if selection.accepted.is_empty() {
        return aur_resolver::finish(state, selection, Ok(()));
    }
    aur_resolver::retry_guard(state, &mut selection)?;

    let mut args = vec![
        "-Sa".to_owned(),
        "--noconfirm".to_owned(),
        "--color".to_owned(),
        "never".to_owned(),
    ];

    match helper {
        "paru" => {
            args.extend([
                "--skipreview".to_owned(),
                "--nouseask".to_owned(),
                "--noupgrademenu".to_owned(),
                "--noremovemake".to_owned(),
                "--nosudoloop".to_owned(),
            ]);
        }

        "yay" => {
            args.extend([
                "--nocleanmenu".to_owned(),
                "--nodiffmenu".to_owned(),
                "--noeditmenu".to_owned(),
                "--noupgrademenu".to_owned(),
                "--noremovemake".to_owned(),
            ]);
        }

        _ => {
            return Err("Unsupported AUR helper".into());
        }
    }

    // A single transaction supervisor keeps the sudo ticket alive.
    // Never ask again or fall back to another authentication backend.
    let mut environment = vec![
        "GIT_TERMINAL_PROMPT=0".to_owned(),
        "PATH=/usr/bin:/bin".to_owned(),
        "PAGER=cat".to_owned(),
        "SUDO_ASKPASS=/usr/bin/false".to_owned(),
    ];
    args.extend([
        "--sudo".to_owned(),
        "/usr/bin/sudo".to_owned(),
        "--sudoflags=-n".to_owned(),
    ]);
    if helper == "yay" {
        args.push("--nosudoloop".to_owned());
    }
    append_log("[AUTH] AUR uses the existing manual authorization session");
    let executable = format!("/usr/bin/{helper}");

    if !std::path::Path::new(&executable).is_file() {
        return Err(format!("AUR helper not found: {executable}"));
    }

    let wrapper = BuildWrapper::create()?;
    args.extend([
        "--makepkg".to_owned(),
        wrapper
            .0
            .to_str()
            .ok_or("Invalid makepkg wrapper path")?
            .to_owned(),
    ]);
    environment.push(executable);

    args.push("--".to_owned());
    args.extend(selection.accepted.iter().cloned());

    environment.extend(args);

    append_log("[AUR] Starting non-interactive manual transaction");

    // Reuse the existing streaming backend.
    // It captures both stdout and stderr into:
    //
    // updates.log
    // progress.log
    //
    // No terminal emulator is created.

    {
        aur_resolver::mark_installation_started(state, &mut selection)?;
        resource::plan(state, &selection)?;
        let result = execute(state, &title, "/usr/bin/env", &environment);

        aur_resolver::finish(state, selection, result)
    }
}

#[path = "aur_resolver.rs"]
mod aur_resolver;

#[path = "resource.rs"]
pub(crate) mod resource;

#[path = "recovery.rs"]
mod recovery;

// A fresh user-owned script exists only for this AUR transaction.
// This is not a security sandbox and never elevates privileges.
struct BuildWrapper(std::path::PathBuf);
impl BuildWrapper {
    fn create() -> Result<Self, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let path = file(&format!(".makepkg-v34-{}", std::process::id()));
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
            .map_err(|e| format!("Build environment adapter: {e}"))?;
        let guard = Self(path);
        out.write_all(include_bytes!("build_env.py"))
            .map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        Ok(guard)
    }
}
impl Drop for BuildWrapper {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
