// Aurora V3.2 resource isolation and durable recovery. No privileged operations here.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const GOVERNOR: &str = include_str!("resource_governor.py");
const PROFILES: [&str; 5] = ["Eco", "Balanced", "Adaptive", "Performance", "Unrestricted"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Policy {
    profile: String,
    protect_desktop: bool,
    memory_pressure: bool,
    disk_pressure: bool,
    respect_battery: bool,
    thermal_aware: bool,
    idle_acceleration: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            profile: "Adaptive".into(),
            protect_desktop: true,
            memory_pressure: true,
            disk_pressure: true,
            respect_battery: true,
            thermal_aware: true,
            idle_acceleration: true,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Journal {
    attempt: i64,
    action: String,
    phase: String,
    baseline: BTreeMap<String, String>,
    observed: BTreeMap<String, String>,
    aur_plan: Option<aur_resolver::Report>,
    completed: bool,
    result_kind: String,
    last_result: String,
    updated_at: String,
}
const JOURNAL: &str = "transaction-v32.json";
fn durable(name: &str, value: &impl Serialize) -> Result<(), String> {
    let path = file(name);
    let temp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        Local::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let result = (|| -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        handle.write_all(&bytes).map_err(|e| e.to_string())?;
        handle.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&temp, &path).map_err(|e| e.to_string())?;
        File::open(directory())
            .and_then(|d| d.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}
fn inventory() -> Result<BTreeMap<String, String>, String> {
    let out = capture("/usr/bin/pacman", &["-Q"], 30)?;
    if out.code != 0 {
        return Err(format!(
            "Cannot read package inventory: {}",
            limited_error(&out.stderr)
        ));
    }
    let mut packages = BTreeMap::new();
    for line in out.stdout.lines() {
        let (name, version) = line.split_once(' ').ok_or("Invalid package inventory")?;
        if !valid_package(name)
            || version.trim().is_empty()
            || packages
                .insert(name.into(), version.trim().into())
                .is_some()
        {
            return Err("Invalid or duplicated package inventory".into());
        }
    }
    if packages.is_empty() {
        return Err("Package inventory is empty".into());
    }
    Ok(packages)
}
fn load() -> Result<Option<Journal>, String> {
    match fs::read(file(JOURNAL)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("Invalid transaction journal: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
fn matched(state: &State) -> Result<Journal, String> {
    let j = load()?.ok_or("Transaction journal missing")?;
    if j.attempt != state.last_attempt {
        return Err("Transaction journal identity mismatch".into());
    }
    Ok(j)
}
const TX_SCOPE: &str = "aurora-transaction.scope";
pub(crate) fn own_transaction_scope() -> bool {
    fs::read_to_string("/proc/self/cgroup")
        .ok()
        .is_some_and(|text| {
            text.lines().any(|line| {
                line.strip_prefix("0::")
                    .and_then(|v| Path::new(v).file_name())
                    .and_then(|v| v.to_str())
                    == Some(TX_SCOPE)
            })
        })
}
pub(crate) fn scope_idle_named(unit: &str) -> Result<(), String> {
    let out = capture(
        "/usr/bin/systemctl",
        &[
            "--user",
            "list-units",
            "--all",
            "--type=scope",
            "--plain",
            "--no-legend",
            "--no-pager",
            unit,
        ],
        8,
    )?;
    if out.code != 0 {
        return Err(format!("Cannot verify {unit} status"));
    }
    for row in out.stdout.lines() {
        let parts: Vec<_> = row.split_whitespace().collect();
        if parts.first() == Some(&unit) {
            // Even a failed scope can contain survivors. Refuse ambiguous states.
            if parts.get(2) != Some(&"inactive") {
                return Err(format!("{unit} is still active or not confirmed idle"));
            }
            let cg = capture(
                "/usr/bin/systemctl",
                &["--user", "show", "--property=ControlGroup", "--value", unit],
                5,
            )?;
            if cg.code != 0 {
                return Err(format!("Cannot inspect {unit} cgroup"));
            }
            let rel = cg.stdout.trim();
            if !rel.is_empty() {
                if !rel.starts_with('/') || rel.split('/').any(|p| p == "..") {
                    return Err("Invalid scope cgroup path".into());
                }
                let path = Path::new("/sys/fs/cgroup")
                    .join(rel.trim_start_matches('/'))
                    .join("cgroup.events");
                match fs::read_to_string(path) {
                    Ok(v) if v.lines().any(|line| line == "populated 0") => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    _ => return Err(format!("{unit} has unverified surviving processes")),
                }
            }
        }
    }
    Ok(())
}
pub(super) fn scope_idle() -> Result<(), String> {
    scope_idle_named("aurora-arg.scope")?;
    if !own_transaction_scope() {
        scope_idle_named(TX_SCOPE)?;
    }
    Ok(())
}
fn quiescent() -> Result<(), String> {
    scope_idle()?;
    if Path::new("/var/lib/pacman/db.lck").exists() {
        return Err("Pacman database locked; recovery deferred".into());
    }
    let out = capture(
        "/usr/bin/pgrep",
        &[
            "-x",
            "pacman|paru|yay|makepkg|flatpak|snap|cc1plus|cc1|rustc|ninja|cmake|ld.lld|mold",
        ],
        5,
    )?;
    if out.code != 1 {
        return Err(
            "Package or build process exists or cannot be verified; recovery deferred".into(),
        );
    }
    Ok(())
}
pub(crate) fn auth_session_active() -> bool {
    own_transaction_scope() && matches!(std::env::var("AURORA_AUTH_SESSION").as_deref(), Ok("1"))
}
fn auth_needed(cfg: &Config, action: &str, automatic: bool) -> bool {
    !automatic && (action == "mirrors" || cfg.pacman || cfg.aur || cfg.flatpak_system || cfg.snap)
}
pub(crate) fn transaction_command(action: &str, automatic: bool) -> Result<Command, String> {
    if !matches!(action, "update" | "mirrors") || (automatic && action != "update") {
        return Err("Unsupported transaction action".into());
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new("/usr/bin/systemd-run");
    cmd.env_remove("AURORA_AUTH_SESSION");
    cmd.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--expand-environment=no",
        "--unit=aurora-transaction.scope",
        "--",
    ]);
    let cfg: Config = read("config.json");
    if auth_needed(&cfg, action, automatic) {
        cmd.arg("/usr/bin/python3")
            .args(["-I", "-S", "-c"])
            .arg(include_str!("auth_session.py"))
            .arg("run")
            .arg(executable)
            .arg(action);
    } else {
        cmd.arg(executable)
            .arg(if automatic { "scheduled" } else { "manual" })
            .arg(action);
    }
    Ok(cmd)
}
#[cfg(test)]
mod auth_tests {
    use super::*;
    #[test]
    fn auth_manual_only() {
        let c = Config::default();
        assert!(auth_needed(&c, "update", false));
        assert!(!auth_needed(&c, "update", true));
    }
    #[test]
    fn auth_user_only_flatpak() {
        let c = Config {
            pacman: false,
            aur: false,
            flatpak_system: false,
            snap: false,
            flatpak_user: true,
            ..Config::default()
        };
        assert!(!auth_needed(&c, "update", false));
        assert!(auth_needed(&c, "mirrors", false));
    }
}

pub(super) fn save_state(state: &State) -> Result<(), String> {
    durable("state.json", state)
}
pub(super) fn begin(state: &State, action: &str) -> Result<(), String> {
    let j = Journal {
        attempt: state.last_attempt,
        action: action.into(),
        phase: "Planning".into(),
        baseline: inventory()?,
        observed: BTreeMap::new(),
        aur_plan: None,
        completed: false,
        result_kind: String::new(),
        last_result: String::new(),
        updated_at: String::new(),
    };
    durable(JOURNAL, &j)
}
pub(super) fn phase(state: &State, title: &str) -> Result<(), String> {
    let mut j = matched(state)?;
    j.phase = title.into();
    durable(JOURNAL, &j)
}
pub(super) fn plan(state: &State, report: &aur_resolver::Report) -> Result<(), String> {
    let mut j = matched(state)?;
    j.aur_plan = Some(report.clone());
    durable(JOURNAL, &j)
}
fn diff(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for (name, version) in after {
        match before.get(name) {
            Some(old) if old != version => {
                changes.insert(name.clone(), format!("{old} -> {version}"));
            }
            None => {
                changes.insert(name.clone(), format!("Added {version}"));
            }
            _ => {}
        }
    }
    for (name, version) in before {
        if !after.contains_key(name) {
            changes.insert(name.clone(), format!("Removed {version}"));
        }
    }
    changes
}
pub(super) fn close(state: &State) -> Result<(), String> {
    let mut j = matched(state)?;
    j.observed = diff(&j.baseline, &inventory()?);
    j.phase = "Reconciled".into();
    j.completed = true;
    j.result_kind = state.result_kind.clone();
    j.last_result = state.last_result.clone();
    j.updated_at = state.updated_at.clone();
    durable(JOURNAL, &j)
}
pub(crate) fn recover(state: &mut State) -> Result<(), String> {
    if !state.busy {
        return Ok(());
    }
    quiescent()?;
    let existing = load()?;
    if let Some(j) = existing.filter(|j| j.attempt == state.last_attempt) {
        let recovered_action = j.action.clone();
        if j.completed {
            state.result_kind = j.result_kind;
            state.last_result = j.last_result;
            state.updated_at = j.updated_at;
        } else {
            state.result_kind = "error".into();
            state.last_result =
                "Interrupted transaction; installed versions reconciled, no automatic retry".into();
            if let Some(report) = j.aur_plan {
                // Existing native Engine V2 post-check; never invokes an installer.
                let result =
                    aur_resolver::finish(state, report, Err("AUR transaction interrupted".into()));
                if let Err(e) = result {
                    if e.starts_with("AUR partial:") {
                        state.result_kind = "partial".into();
                    }
                    state.last_result = e;
                }
            }
            close(state)?;
        }
        crate::activity::remember(state, &recovered_action);
    } else {
        state.result_kind = "error".into();
        state.last_result =
            "Previous operation interrupted; no matching recovery journal. Inspect logs.".into();
    }
    state.active_action.clear();
    state.busy = false;
    state.status = "Ready".into();
    durable("state.json", state)
}
pub(super) fn command(state: &State, title: &str, program: &str, args: &[String]) -> Command {
    if title.starts_with("AUR —") {
        let mut cmd = Command::new("/usr/bin/python3");
        cmd.arg("-c")
            .arg(GOVERNOR)
            .arg("run")
            .arg(directory())
            .arg(state.last_attempt.to_string())
            .arg(GOVERNOR)
            .arg(program)
            .args(args);
        cmd
    } else {
        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd
    }
}
pub(crate) fn settings_ui(ui: &mut eframe::egui::Ui) {
    let mut p: Policy = read("resource-policy.json");
    if !PROFILES.contains(&p.profile.as_str()) {
        p = Policy::default();
    }
    crate::design::section(ui, "Performance & resources");
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for name in PROFILES {
            changed |= ui
                .selectable_value(&mut p.profile, name.into(), name)
                .changed();
        }
    });
    for (enabled, label) in [
        (&mut p.protect_desktop, "Protect desktop responsiveness"),
        (&mut p.memory_pressure, "React to memory pressure"),
        (&mut p.disk_pressure, "Reduce disk contention"),
        (&mut p.respect_battery, "Respect battery power"),
        (&mut p.thermal_aware, "Thermal-aware scheduling"),
        (&mut p.idle_acceleration, "Accelerate when system is idle"),
    ] {
        changed |= ui.checkbox(enabled, label).changed();
    }
    crate::design::caption(ui, "CPU limits adapt during a controlled AUR operation. Job hints, initial memory budget and Unrestricted take effect on the next operation. Critical memory protection remains enabled in limited profiles.");
    if changed {
        if let Err(e) = durable("resource-policy.json", &p) {
            ui.colored_label(
                eframe::egui::Color32::RED,
                format!("Cannot save policy: {e}"),
            );
        }
    }
}
pub(crate) fn activity_ui(ui: &mut eframe::egui::Ui, state: &State) {
    let v: serde_json::Value = read("resource-status.json");
    let now = Local::now().timestamp() as f64;
    let fresh = state.busy
        && v["active"].as_bool() == Some(true)
        && v["attempt"].as_i64() == Some(state.last_attempt)
        && v["time"]
            .as_f64()
            .is_some_and(|t| t <= now + 2.0 && now - t <= 15.0);
    if fresh {
        eframe::egui::CollapsingHeader::new("Resource Governor")
            .default_open(false)
            .show(ui, |ui| {
                ui.label(format!(
                    "{} · {}",
                    v["profile"].as_str().unwrap_or("Unknown"),
                    v["status"].as_str().unwrap_or("Unknown")
                ));
                let percent = |key: &str| {
                    v[key]
                        .as_f64()
                        .map(|n| format!("{n:.1}%"))
                        .unwrap_or("Unavailable".into())
                };
                let gib = |key: &str| {
                    v[key]
                        .as_u64()
                        .map(|n| format!("{:.2} GiB", n as f64 / 1073741824.0))
                        .unwrap_or("Unavailable".into())
                };
                ui.label(format!(
                    "Scope CPU: {} of available CPU capacity · quota: {} of one CPU",
                    percent("cpu"),
                    percent("quota")
                ));
                if let Some(n) = v["cpu"].as_f64() {
                    ui.add(
                        eframe::egui::ProgressBar::new((n / 100.0).clamp(0.0, 1.0) as f32)
                            .desired_width(180.0),
                    );
                }
                ui.label(format!(
                    "Host CPU: {} · estimated other load: {}",
                    percent("host_cpu"),
                    percent("foreground")
                ));
                ui.label(format!(
                    "Scope RAM: {} · swap: {} · memory high: {}",
                    gib("memory"),
                    gib("swap"),
                    gib("memory_high")
                ));
                if let (Some(n), Some(h)) = (v["memory"].as_u64(), v["memory_high"].as_u64()) {
                    if h > 0 {
                        ui.add(
                            eframe::egui::ProgressBar::new(
                                (n as f64 / h as f64).clamp(0.0, 1.0) as f32
                            )
                            .desired_width(180.0),
                        );
                    }
                }
                ui.label(format!(
                    "System PSI (10 s): CPU {} · memory {} · I/O {}",
                    percent("cpu_psi"),
                    percent("memory_psi"),
                    percent("io_psi")
                ));
                ui.label(format!(
                    "Scope memory PSI: {} · available RAM: {}",
                    percent("build_memory_psi"),
                    gib("available")
                ));
                ui.label(format!(
                    "CPU temperature: {} · battery: {} · scope OOM kills: {}",
                    v["temperature"]
                        .as_f64()
                        .map(|t| format!("{t:.0} °C"))
                        .unwrap_or("Unavailable".into()),
                    v["on_battery"]
                        .as_bool()
                        .map(|v| if v {
                            "Discharging"
                        } else {
                            "Not detected as discharging"
                        })
                        .unwrap_or("Unavailable"),
                    v["memory_events"]["oom_kill"]
                        .as_u64()
                        .map(|n| n.to_string())
                        .unwrap_or("Unavailable".into())
                ));
                ui.label(format!(
                    "Build job hint: {}",
                    v["jobs"]
                        .as_u64()
                        .map(|n| n.to_string())
                        .unwrap_or("None".into())
                ));
            });
    }
    if !state.busy {
        if let Ok(Some(j)) = load() {
            if j.attempt == state.last_attempt && j.completed {
                eframe::egui::CollapsingHeader::new(format!("Observed package changes ({})",j.observed.len())).show(ui, |ui| {
                crate::design::caption(ui, "Inventory difference; not proof that Aurora caused every change. AUR target verification remains in the Engine V2 report.");
                eframe::egui::ScrollArea::vertical().id_salt("arg-inventory").max_height(160.0).show(ui, |ui| {
                    for (name, change) in &j.observed { ui.label(format!("{name}: {change}")); }
                });
            });
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arg_inventory_diff() {
        let a = BTreeMap::from([
            ("old".into(), "1".into()),
            ("changed".into(), "1".into()),
            ("same".into(), "2".into()),
        ]);
        let b = BTreeMap::from([
            ("new".into(), "2".into()),
            ("changed".into(), "3".into()),
            ("same".into(), "2".into()),
        ]);
        let d = diff(&a, &b);
        assert_eq!(d.len(), 3);
        assert_eq!(d["changed"], "1 -> 3");
        assert_eq!(d["old"], "Removed 1");
    }
    #[test]
    fn arg_safe_policy_defaults() {
        let p: Policy = serde_json::from_str("{}").unwrap();
        assert_eq!(p.profile, "Adaptive");
        assert!(p.memory_pressure && p.protect_desktop);
    }
    #[test]
    fn arg_invalid_journal_rejected() {
        assert!(serde_json::from_str::<Journal>("{}").is_err());
    }
}
