use crate::{design as d, model::*};

use eframe::egui::{self, RichText, TextEdit, Ui};

use fs2::FileExt;

use std::{
    fs::OpenOptions,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pacman,
    FlatpakUser,
    FlatpakSystem,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.eq_ignore_ascii_case("options")
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn valid_url(url: &str, pacman: bool) -> bool {
    if url.len() > 1000 || !url.starts_with("https://") {
        return false;
    }

    let normalized = if pacman {
        url.replace("$repo", "repo").replace("$arch", "arch")
    } else {
        url.to_owned()
    };

    let rest = &normalized["https://".len()..];

    !rest.is_empty()
        && !rest.starts_with('/')
        && !rest.contains('$')
        && rest.bytes().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, b'.' | b'-' | b'_' | b'~' | b'/' | b':' | b'%' | b'+')
        })
        && (pacman || url.ends_with(".flatpakrepo"))
}

fn hardware_section<'a>(hardware: &'a str, title: &str) -> Vec<&'a str> {
    let marker = format!("=== {title} ===");

    hardware
        .lines()
        .skip_while(|line| line.trim() != marker)
        .skip(1)
        .take_while(|line| !line.starts_with("==="))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

pub struct SourceEditor {
    kind: Kind,
    name: String,
    url: String,
    consent: bool,
    expanded: bool,
    message: String,
    worker: Option<Receiver<Result<String, String>>>,
}

impl SourceEditor {
    pub fn new() -> Self {
        Self {
            kind: Kind::Pacman,
            name: String::new(),
            url: String::new(),
            consent: false,
            expanded: false,
            message: String::new(),
            worker: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.worker.is_some()
    }

    pub fn poll(&mut self) {
        match self.worker.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(Ok(message))) => {
                self.message = message;
                self.worker = None;
                self.name.clear();
                self.url.clear();
                self.consent = false;
                self.expanded = false;

                let _ = request("check");
            }

            Some(Ok(Err(error))) => {
                self.message = error;
                self.worker = None;
            }

            Some(Err(TryRecvError::Disconnected)) => {
                self.message = "Repository worker disconnected".into();
                self.worker = None;
            }

            _ => {}
        }
    }

    fn add(&mut self, ctx: egui::Context) {
        if self.busy() {
            return;
        }

        let name = self.name.trim().to_owned();
        let url = self.url.trim().to_owned();
        let kind = self.kind;

        if !valid_name(&name) {
            self.message = "Invalid repository name".into();
            return;
        }

        if !valid_url(&url, kind == Kind::Pacman) {
            self.message = "Invalid HTTPS repository URL".into();
            return;
        }

        if !self.consent {
            return;
        }

        let (tx, rx) = mpsc::channel();

        self.worker = Some(rx);
        self.message = "Adding repository...".into();

        thread::spawn(move || {
            let result = (|| {
                // Coordinate with every managed transaction.
                let manual = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(file("manual.lock"))
                    .map_err(|e| e.to_string())?;

                FileExt::try_lock_exclusive(&manual)
                    .map_err(|_| "Another manual operation is active".to_owned())?;

                let operation = operation_lock().map_err(|e| e.to_string())?;

                FileExt::try_lock_exclusive(&operation)
                    .map_err(|_| "Finish the current operation first".to_owned())?;

                let mut command = match kind {
                    Kind::Pacman => {
                        if !crate::admin::ready() {
                            return Err("Update the administrator component \
                                 in Settings first."
                                .into());
                        }

                        let mut command = Command::new("/usr/bin/pkexec");

                        command.args([
                            "--disable-internal-agent",
                            crate::admin::HELPER,
                            "add-repository",
                            &name,
                            &url,
                        ]);

                        command
                    }

                    Kind::FlatpakUser | Kind::FlatpakSystem => {
                        if !exists("flatpak") {
                            return Err("Flatpak is unavailable".into());
                        }

                        let mut command = Command::new("/usr/bin/flatpak");

                        command.args([
                            if kind == Kind::FlatpakUser {
                                "--user"
                            } else {
                                "--system"
                            },
                            "remote-add",
                            "--from",
                            &name,
                            &url,
                        ]);

                        command
                    }
                };

                let output = command
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| e.to_string())?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);

                    let stdout = String::from_utf8_lossy(&output.stdout);

                    return Err(format!("Cannot add repository: {stderr} {stdout}")
                        .chars()
                        .take(1500)
                        .collect());
                }

                Ok(format!("Repository {name} added successfully"))
            })();

            let _ = tx.send(result);

            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut Ui, state: &State, other_busy: bool) {
        let p = d::palette(ui);

        d::section(ui, "Repositories");

        for (title, marker, icon) in [
            ("Pacman repositories", "Repositories", d::Icon::Package),
            ("Flatpak — user", "Flatpak user remotes", d::Icon::Layers),
            (
                "Flatpak — system",
                "Flatpak system remotes",
                d::Icon::Layers,
            ),
        ] {
            let entries = hardware_section(&state.hardware, marker);

            ui.collapsing(title, |ui| {
                if entries.is_empty() {
                    d::caption(ui, "No repository information available");
                }

                for entry in entries {
                    ui.horizontal_wrapped(|ui| {
                        d::icon(ui, icon, p.muted);
                        ui.label(entry);
                    });
                }
            });
        }

        ui.add_space(8.0);

        let enabled = !state.busy && !other_busy && !self.busy();

        ui.horizontal_wrapped(|ui| {
            if d::action(ui, "Add repository", true, enabled).clicked() {
                self.expanded = !self.expanded;
            }

            if d::action(ui, "Refresh repository list", false, enabled).clicked() {
                let _ = request("check");
            }
        });

        if self.expanded {
            ui.add_space(8.0);

            d::panel(ui, |ui| {
                ui.label(RichText::new("New repository").size(15.0).strong());

                ui.horizontal_wrapped(|ui| {
                    for (kind, title) in [
                        (Kind::Pacman, "Pacman"),
                        (Kind::FlatpakUser, "Flatpak user"),
                        (Kind::FlatpakSystem, "Flatpak system"),
                    ] {
                        if d::chip(ui, title, self.kind == kind) {
                            self.kind = kind;
                            self.consent = false;
                        }
                    }
                });

                d::caption(ui, "Repository name");

                ui.add(
                    TextEdit::singleline(&mut self.name)
                        .desired_width(d::remaining(ui))
                        .hint_text("repository-name"),
                );

                d::caption(ui, "Repository URL");

                ui.add(
                    TextEdit::singleline(&mut self.url)
                        .desired_width(d::remaining(ui))
                        .hint_text(if self.kind == Kind::Pacman {
                            "https://example.org/$repo/$arch"
                        } else {
                            "https://example.org/app.flatpakrepo"
                        }),
                );

                if self.kind == Kind::Pacman {
                    d::caption(
                        ui,
                        "Packages must have trusted signatures. \
                         Repository signing keys are not imported automatically.",
                    );

                    d::caption(
                        ui,
                        "New repositories are appended at the end \
                         of pacman.conf, preserving existing priority.",
                    );
                } else {
                    d::caption(ui, "Use a trusted publisher's .flatpakrepo file.");
                }

                ui.checkbox(
                    &mut self.consent,
                    "I trust this repository and its publisher",
                );

                let valid = valid_name(self.name.trim())
                    && valid_url(self.url.trim(), self.kind == Kind::Pacman)
                    && self.consent;

                ui.horizontal(|ui| {
                    if d::action(ui, "Add source", true, valid && enabled).clicked() {
                        self.add(ui.ctx().clone());
                    }

                    if d::action(ui, "Cancel", false, !self.busy()).clicked() {
                        self.expanded = false;
                        self.consent = false;
                    }
                });
            });
        }

        if self.busy() {
            ui.spinner();
        }

        if !self.message.is_empty() {
            d::caption(ui, &self.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_names() {
        assert!(valid_name("custom-repo"));
        assert!(!valid_name("options"));
        assert!(!valid_name("-option"));
        assert!(!valid_name("repo\n[options]"));
        assert!(!valid_name("../repo"));
    }

    #[test]
    fn pacman_urls() {
        assert!(valid_url("https://example.org/$repo/$arch", true));

        assert!(!valid_url("http://example.org/repo", true));

        assert!(!valid_url("https://example.org/$(id)", true));

        assert!(!valid_url("https://example.org/\nSigLevel=Never", true));
    }

    #[test]
    fn flatpak_urls() {
        assert!(valid_url("https://example.org/apps.flatpakrepo", false));

        assert!(!valid_url("https://example.org/$arch", false));
    }

    #[test]
    fn repository_inventory() {
        let data = "=== Repositories ===\ncore\nextra\n\n\
             === Processor ===\nCPU\n";

        assert_eq!(
            hardware_section(data, "Repositories"),
            vec!["core", "extra"],
        );
    }
}
