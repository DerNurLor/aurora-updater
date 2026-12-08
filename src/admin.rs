use crate::model;
use eframe::egui;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

pub const HELPER: &str = "/usr/local/libexec/aurora-update";

const HELPER_SOURCE: &[u8] = include_bytes!("../root-helper.sh");

#[derive(Clone, Copy)]
enum Action {
    Check,
    Install,
    Authorize,
    Revoke,
}

struct ResultState {
    ready: bool,
    passwordless: bool,
    message: String,
}

pub fn ready() -> bool {
    let path = Path::new(HELPER);

    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };

    if !meta.file_type().is_file()
        || meta.uid() != 0
        || meta.gid() != 0
        || meta.mode() & 0o022 != 0
        || meta.mode() & 0o111 == 0
    {
        return false;
    }

    fs::read(path)
        .map(|data| data == HELPER_SOURCE)
        .unwrap_or(false)
}

pub fn passwordless() -> bool {
    if !ready() {
        return false;
    }

    Command::new("/usr/bin/sudo")
        .args(["-n", "-k", "--", HELPER, "probe"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn privileged(program: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new("/usr/bin/pkexec")
        .arg("--disable-internal-agent")
        .arg(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Cannot start administrator authentication: {error}"))?;

    if output.status.success() {
        return Ok(());
    }

    let code = output.status.code().unwrap_or(-1);

    if code == 126 {
        return Err("Administrator authentication cancelled.".into());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    let details: String = format!("{stderr}\n{stdout}")
        .trim()
        .chars()
        .take(2500)
        .collect();

    if code == 127 {
        return Err(format!(
            "Administrator authorization failed. \
             Make sure the KDE Polkit agent is running. {details}"
        ));
    }

    Err(format!(
        "Administrator operation failed ({code}): {details}"
    ))
}

fn install_helper() -> Result<(), String> {
    if ready() {
        return Ok(());
    }

    model::init().map_err(|e| e.to_string())?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();

    let temp = model::directory().join(format!("helper-{}-{nonce}.tmp", std::process::id()));

    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| e.to_string())?;

        file.write_all(HELPER_SOURCE).map_err(|e| e.to_string())?;

        file.sync_all().map_err(|e| e.to_string())?;

        drop(file);

        let source = temp.to_str().ok_or("Unsupported temporary path")?;

        privileged(
            "/usr/bin/install",
            &[
                "-D", "-o", "root", "-g", "root", "-m", "0755", "--", source, HELPER,
            ],
        )?;

        if !ready() {
            return Err("Installed helper failed integrity verification.".into());
        }

        Ok(())
    })();

    let _ = fs::remove_file(&temp);

    result
}

fn perform(action: Action) -> Result<String, String> {
    match action {
        Action::Check => Ok(String::new()),

        Action::Install => {
            install_helper()?;
            Ok("Administrator component is ready.".into())
        }

        Action::Authorize => {
            install_helper()?;

            privileged(HELPER, &["authorize"])?;

            if !passwordless() {
                return Err("Policy installed, but passwordless authorization \
                     could not be verified."
                    .into());
            }

            Ok("Passwordless updates enabled.".into())
        }

        Action::Revoke => {
            install_helper()?;

            privileged(HELPER, &["revoke"])?;

            if passwordless() {
                return Ok("Aurora policy removed. Another sudo policy \
                     still grants access."
                    .into());
            }

            Ok("Passwordless Aurora permissions removed.".into())
        }
    }
}

pub struct Admin {
    ready: bool,
    passwordless: bool,
    consent: bool,
    message: String,
    receiver: Option<Receiver<ResultState>>,
}

impl Admin {
    pub fn new() -> Self {
        let mut admin = Self {
            ready: false,
            passwordless: false,
            consent: false,
            message: String::new(),
            receiver: None,
        };

        admin.start(Action::Check);

        admin
    }

    pub fn busy(&self) -> bool {
        self.receiver.is_some()
    }

    pub fn install(&mut self) {
        self.start(Action::Install);
    }

    fn start(&mut self, action: Action) {
        if self.busy() {
            return;
        }

        let (sender, receiver) = mpsc::channel();

        self.receiver = Some(receiver);

        self.message = match action {
            Action::Check => "Checking permissions...",
            Action::Install => "Waiting for administrator authorization...",
            Action::Authorize => "Configuring restricted sudo permissions...",
            Action::Revoke => "Removing Aurora permissions...",
        }
        .into();

        thread::spawn(move || {
            let message = match perform(action) {
                Ok(message) => message,
                Err(error) => error,
            };

            let state = ResultState {
                ready: ready(),
                passwordless: passwordless(),
                message,
            };

            let _ = sender.send(state);
        });
    }

    pub fn poll(&mut self) {
        let result = match self.receiver.as_ref().map(|r| r.try_recv()) {
            Some(Ok(result)) => result,

            Some(Err(TryRecvError::Disconnected)) => {
                self.receiver = None;
                self.message = "Administrator worker disconnected.".into();
                return;
            }

            _ => return,
        };

        self.receiver = None;
        self.ready = result.ready;
        self.passwordless = result.passwordless;
        self.message = result.message;
        self.consent = false;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, transaction_busy: bool) {
        use crate::design as d;

        let p = d::palette(ui);

        if self.busy() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(&self.message);
            });
            return;
        }

        d::setting(
            ui,
            "System authorization",
            "Administrator access through Polkit.",
            |ui| {
                if self.ready {
                    d::status(ui, "Configured", p.success);
                } else {
                    d::status(ui, "Required", p.warning);
                }
            },
        );

        if !self.ready {
            if d::action(ui, "Set up administrator access", true, !transaction_busy).clicked() {
                self.start(Action::Install);
            }
        } else {
            d::setting(
                ui,
                "Passwordless updates",
                "Restricted sudo authorization for update operations.",
                |ui| {
                    if self.passwordless {
                        d::status(ui, "Enabled", p.success);
                    } else {
                        d::status(ui, "Disabled", p.muted);
                    }
                },
            );

            if !self.passwordless {
                ui.checkbox(
                    &mut self.consent,
                    "Allow unattended system updates without a password.",
                );

                if d::action(
                    ui,
                    "Enable passwordless updates",
                    true,
                    self.consent && !transaction_busy,
                )
                .clicked()
                {
                    self.start(Action::Authorize);
                }
            } else {
                if d::action(ui, "Revoke Aurora permissions", false, !transaction_busy).clicked() {
                    self.start(Action::Revoke);
                }
            }

            if d::action(ui, "Refresh authorization status", false, !transaction_busy).clicked() {
                self.start(Action::Check);
            }
        }

        if !self.message.is_empty() {
            d::caption(ui, &self.message);
        }
    }
}
