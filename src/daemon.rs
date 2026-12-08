use crate::{backend, model::*};
use chrono::Local;
use fs2::FileExt;
use std::{
    fs::OpenOptions,
    thread,
    time::{Duration, Instant},
};

fn dispatch_locked(
    gate: &std::fs::File,
    state: &mut State,
    action: &str,
    automatic: bool,
    session: &mut Option<crate::lifetime::Session>,
) -> Result<(), Box<dyn std::error::Error>> {
    let cfg: Config = read("config.json");
    let needs_session = !automatic && crate::lifetime::required(&cfg, action);
    if needs_session && !crate::desktop::instance_running("gui.lock") {
        eprintln!("Manual privileged request discarded: no GUI instance");
        return Ok(());
    }
    // Never use the lifetime ticket for scheduled work. This preserves existing
    // explicit automatic authorization and the restricted sudo -n -k path.
    let mut command = if needs_session {
        None
    } else {
        Some(backend::resource::transaction_command(action, automatic)?)
    };
    if needs_session && !session.as_mut().is_some_and(|s| s.alive()) {
        *session = None;
        let msg = "Administrator session unavailable. Open Settings and authorize again.";
        eprintln!("{msg}");
        let _ = std::process::Command::new("/usr/bin/notify-send")
            .args(["Aurora Update", msg])
            .status();
        return Ok(());
    }
    FileExt::unlock(gate)?;
    let result = if let Some(cmd) = command.as_mut() {
        cmd.stdin(std::process::Stdio::null())
            .status()
            .map_err(|e| e.to_string())
            .map(|s| {
                if s.success() {
                    0
                } else {
                    s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(125)
                }
            })
    } else {
        match session.as_mut() {
            Some(s) => s.submit(action),
            None => Err("Administrator session missing".into()),
        }
    };
    FileExt::lock_exclusive(gate)?;
    *state = read("state.json");
    match result {
        Ok(0) => {}
        Ok(code) => {
            eprintln!("Aurora transaction worker exited: {code}; see Activity / authorization.log")
        }
        Err(e) => {
            eprintln!("Aurora transaction worker: {e}");
            if needs_session {
                *session = None;
            }
            let _ = std::process::Command::new("/usr/bin/notify-send")
                .args(["Aurora Update", &e])
                .status();
        }
    }
    Ok(())
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    init()?;

    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file("daemon.lock"))?;

    if FileExt::try_lock_exclusive(&lock).is_err() {
        return Ok(());
    }

    let gate = operation_lock()?;
    FileExt::lock_exclusive(&gate)?;

    let mut state: State = read("state.json");

    backend::resource::recover(&mut state)?;
    state.status = "Starting".into();

    let _ = write("state.json", &state);

    // Do not execute stale update requests after a restart.
    let _ = take_request("update");
    let _ = take_request("mirrors");
    let _ = take_request("auth-close");
    let _ = std::fs::remove_file(file("tray-exit"));

    FileExt::unlock(&gate)?;
    crate::desktop::start_tray();

    let mut last_scan: Option<Instant> = None;
    let mut session: Option<crate::lifetime::Session> = None;
    let mut wake = crate::runtime::Wake::new();
    const EVENTS: &[&str] = &[
        "state.json",
        "config.json",
        "request-check",
        "request-update",
        "request-mirrors",
        "request-auth",
        "request-auth-close",
        "tray-exit",
        "automation-paused",
    ];

    loop {
        if FileExt::try_lock_exclusive(&gate).is_err() {
            thread::sleep(Duration::from_secs(2));
            continue;
        }

        state = read("state.json");
        if state.busy {
            match backend::resource::recover(&mut state) {
                Ok(()) => {
                    let _ = take_request("update");
                    let _ = take_request("mirrors");
                    last_scan = None;
                }
                Err(e) => eprintln!("Aurora recovery deferred: {e}"),
            }
            FileExt::unlock(&gate)?;
            thread::sleep(Duration::from_secs(2));
            continue;
        }

        if crate::desktop::exit_requested() {
            // Gate is held, state is idle. Discard not-yet-started requests, not running work.
            for action in ["check", "update", "mirrors", "auth", "auth-close"] {
                let _ = take_request(action);
            }
        }
        if crate::desktop::exit_if_idle(&state) {
            // No update lock or live transaction can be present at this point.
            let _ = take_request("auth");
            let _ = take_request("auth-close");
            let start = Instant::now();
            if let Some(s) = session.take() {
                s.close();
            }
            eprintln!(
                "Aurora: authorization and daemon exit ready after {} ms",
                start.elapsed().as_millis()
            );
            return Ok(());
        }

        let cfg: Config = read("config.json");

        if crate::desktop::exit_requested()
            && !file("request-update").exists()
            && !file("request-mirrors").exists()
        {
            FileExt::unlock(&gate)?;
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        if session.as_mut().is_some_and(|s| !s.alive()) {
            session = None;
        }
        if take_request("auth-close") {
            let _ = take_request("auth");
            if let Some(s) = session.take() {
                s.close();
            }
        }
        if take_request("auth")
            && crate::desktop::instance_running("gui.lock")
            && !crate::desktop::exit_requested()
            && session.is_none()
        {
            FileExt::unlock(&gate)?;
            match crate::lifetime::Session::start() {
                Ok(s) => session = Some(s),
                Err(e) => {
                    eprintln!("{e}");
                    let _ = std::process::Command::new("/usr/bin/notify-send")
                        .args(["Aurora Update", &e])
                        .status();
                }
            }
            FileExt::lock_exclusive(&gate)?;
            // Always reload state/config after authorization, which can take time.
            FileExt::unlock(&gate)?;
            continue;
        }
        if take_request("update") {
            dispatch_locked(&gate, &mut state, "update", false, &mut session)?;
            last_scan = None;
        } else if take_request("mirrors") {
            dispatch_locked(&gate, &mut state, "mirrors", false, &mut session)?;
            last_scan = None;
        } else {
            let elapsed = last_scan.map(|i| i.elapsed().as_secs());

            let periodic = elapsed
                .map(|s| s >= cfg.interval.clamp(1, 1440) * 60)
                .unwrap_or(true);

            if take_request("check") || periodic {
                backend::scan(&cfg, &mut state);
                last_scan = Some(Instant::now());

                let latest_config: Config = read("config.json");

                if serde_json::to_string(&latest_config).ok() != serde_json::to_string(&cfg).ok() {
                    last_scan = None;
                    FileExt::unlock(&gate)?;
                    continue;
                }

                if cfg.mode == Mode::Instant
                    && cfg.auto_authorized
                    && crate::desktop::automation_allowed()
                    && state.updates() > 0
                    && Local::now().timestamp() - state.last_attempt >= 3600
                {
                    dispatch_locked(&gate, &mut state, "update", true, &mut session)?;
                    if !state.busy {
                        backend::scan(&cfg, &mut state);
                        last_scan = Some(Instant::now());
                    }
                }
            }

            if !state.busy
                && cfg.mode == Mode::Fixed
                && cfg.auto_authorized
                && crate::desktop::automation_allowed()
            {
                if let Some(slot) = due_slot(&cfg, &state.slots, Local::now()) {
                    let today = Local::now().format("%Y-%m-%d").to_string();

                    state.slots.retain(|s| s.starts_with(&today));
                    state.slots.push(slot);

                    let _ = write("state.json", &state);

                    dispatch_locked(&gate, &mut state, "update", true, &mut session)?;
                    last_scan = None;
                }
            }
        }

        FileExt::unlock(&gate)?;

        if crate::desktop::exit_requested() {
            thread::sleep(Duration::from_millis(100));
        } else {
            wake.wait(Duration::from_secs(10), EVENTS);
        }
    }
}

// Manual transactions originate from the desktop application.
// This allows Polkit to associate authentication with the GUI session.
pub fn manual(action: &str) -> Result<(), Box<dyn std::error::Error>> {
    worker(action, false)
}
pub fn scheduled(action: &str) -> Result<(), Box<dyn std::error::Error>> {
    worker(action, true)
}
fn worker(action: &str, automatic: bool) -> Result<(), Box<dyn std::error::Error>> {
    if !backend::resource::own_transaction_scope() {
        if !automatic && backend::resource::scope_idle_named("aurora-auth-lifetime.scope").is_err()
        {
            return Err("Use the running Aurora GUI for an authorized manual transaction".into());
        }
        let status = backend::resource::transaction_command(action, automatic)?
            .stdin(std::process::Stdio::null())
            .status()?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("Transaction scope launch: {status}").into())
        };
    }
    if !matches!(action, "update" | "mirrors") {
        return Err("Unsupported manual operation".into());
    }

    init()?;

    let manual_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file("manual.lock"))?;

    if FileExt::try_lock_exclusive(&manual_lock).is_err() {
        return Ok(());
    }

    let gate = operation_lock()?;

    FileExt::lock_exclusive(&gate)?;

    if crate::desktop::exit_requested() {
        return Err("Aurora is exiting; no new transaction started".into());
    }
    let config: Config = read("config.json");
    let mut state: State = read("state.json");

    if state.busy {
        backend::resource::recover(&mut state)?;
        return Err("Previous transaction recovered; start a fresh operation explicitly".into());
    }
    if automatic
        && (action != "update"
            || config.mode == Mode::Manual
            || !config.auto_authorized
            || !crate::desktop::automation_allowed())
    {
        return Err("Scheduled operation is no longer authorized".into());
    }
    backend::run_job(&config, &mut state, action, automatic);

    if !crate::desktop::exit_requested() {
        let _ = request("check");
    }

    FileExt::unlock(&gate)?;

    Ok(())
}
