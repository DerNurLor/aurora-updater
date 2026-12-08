use crate::{design as d, model::*};

use eframe::egui::{self, Align, Layout, RichText, ScrollArea, TextEdit, Ui};

use serde::{Deserialize, Serialize};

use std::{
    collections::BTreeMap,
    fs,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

const DOWNLOAD_CONFIG: &str = "/etc/aurora-updater-downloads.conf";

const MIRROR_API: &str = "https://archlinux.org/mirrors/status/json/";

// ========================================
// TERMINAL OUTPUT
// ========================================

pub fn clean_terminal(input: &str) -> String {
    let mut result = String::with_capacity(input.len());

    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }

                Some(']') => {
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }

                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }

                _ => {}
            },

            '\r' => {
                if chars.peek() != Some(&'\n') {
                    result.push('\n');
                }
            }

            '\n' | '\t' => result.push(c),

            _ if !c.is_control() => result.push(c),

            _ => {}
        }
    }

    result
}

fn percent(line: &str) -> Option<f32> {
    line.split_whitespace().rev().find_map(|token| {
        let number = token.strip_suffix('%')?;

        let number = number.parse::<f32>().ok()?;

        if number.is_finite() && (0.0..=100.0).contains(&number) {
            Some(number / 100.0)
        } else {
            None
        }
    })
}

fn counter(line: &str) -> Option<(usize, usize)> {
    let start = line.find('(')?;
    let end = line[start + 1..].find(')')? + start + 1;

    let (a, b) = line[start + 1..end].split_once('/')?;

    let current = a.trim().parse::<usize>().ok()?;
    let total = b.trim().parse::<usize>().ok()?;

    if total == 0 || current > total {
        return None;
    }

    Some((current, total))
}

fn after_counter(line: &str) -> &str {
    line.split_once(')')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(line)
}

fn rate_unit(token: &str) -> bool {
    matches!(
        token,
        "B/s" | "KiB/s" | "MiB/s" | "GiB/s" | "TiB/s" | "kB/s" | "KB/s" | "MB/s" | "GB/s"
    )
}

// ========================================
// TRANSACTION DATA
// ========================================

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Download {
    name: String,
    amount: String,
    speed: String,
    eta: String,
    fraction: Option<f32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    attempt: i64,
    operation: String,

    phase: String,
    fraction: Option<f32>,

    current_package: String,

    current: usize,
    total: usize,

    speed: String,
    amount: String,
    planned_size: String,
    eta: String,

    active: BTreeMap<String, Download>,

    limited: bool,
    completed: bool,
    build_package: String,
    source_file: String,
    targets: Vec<String>,
    pacman_plan: Vec<String>,
    pacman_plan_expected: usize,
    collecting_plan: bool,
    observed: BTreeMap<String, String>,
    install_sample: Option<(u64, usize)>,
    install_last_done: usize,
    install_last_total: usize,
    install_rate: Option<f64>,
    install_eta: Option<u64>,
}

impl Progress {
    pub fn start(attempt: i64, operation: &str, targets: Vec<String>) -> Self {
        Self {
            attempt,
            operation: operation.into(),
            targets,
            ..Self::default()
        }
    }

    pub fn label_for(state: &State) -> String {
        if !state.busy {
            return String::new();
        }
        let p: Self = read("transaction-progress.json");
        if p.matches_state(state) && !p.phase.is_empty() {
            p.phase
        } else {
            state.status.clone()
        }
    }

    pub fn matches_state(&self, state: &State) -> bool {
        state.busy
            && !self.completed
            && self.attempt == state.last_attempt
            && !self.operation.is_empty()
            && self.operation == state.status
    }

    pub fn observe_at(&mut self, line: &str, elapsed_ms: u64) {
        for line in clean_terminal(line).lines() {
            // Transaction identity originates in execute(), never in arbitrary tool output.
            if line.trim_start().starts_with("AURORA_OPERATION ") {
                continue;
            }
            self.handle_line(line);
            let rest = after_counter(line);
            let installation = rest.split_whitespace().next().is_some_and(|op| {
                matches!(
                    op,
                    "installing" | "upgrading" | "reinstalling" | "downgrading" | "removing"
                )
            });
            if self.phase == "Installing packages" && installation {
                if let Some((current, total)) = counter(line) {
                    let done = if percent(line).is_some_and(|p| p >= 1.0) {
                        current
                    } else {
                        current.saturating_sub(1)
                    };
                    self.sample_install(elapsed_ms, done, total);
                }
            }
        }
    }

    fn sample_install(&mut self, ms: u64, done: usize, total: usize) {
        if total != self.install_last_total || done < self.install_last_done {
            self.install_sample = None;
            self.install_rate = None;
            self.install_eta = None;
        }
        self.install_last_total = total;
        self.install_last_done = done;
        let (start, initial) = *self.install_sample.get_or_insert((ms, done));
        let elapsed = ms.saturating_sub(start);
        if done > initial && elapsed >= 2000 {
            let rate = (done - initial) as f64 * 1000.0 / elapsed as f64;
            self.install_rate = Some(rate);
            self.install_eta = Some(((total.saturating_sub(done)) as f64 / rate).ceil() as u64);
        }
    }

    pub fn finish_stream(&mut self) {
        self.phase("Finalizing transaction");
    }

    fn record(&mut self, name: &str, status: &str) {
        if !name.is_empty()
            && name.len() <= 512
            && (self.observed.contains_key(name) || self.observed.len() < 4096)
        {
            self.observed.insert(name.to_owned(), status.to_owned());
        }
    }

    fn phase(&mut self, phase: &str) {
        if self.phase == phase {
            return;
        }

        self.phase = phase.into();

        self.fraction = None;
        self.current_package.clear();

        self.current = 0;
        self.total = 0;

        self.speed.clear();
        self.amount.clear();
        self.eta.clear();
        self.install_sample = None;
        self.install_last_done = 0;
        self.install_last_total = 0;
        self.install_rate = None;
        self.install_eta = None;

        self.active.clear();
    }

    fn native_download(&mut self, line: &str) -> bool {
        let tokens: Vec<&str> = line.split_whitespace().collect();

        let Some(index) = tokens.iter().position(|token| rate_unit(token)) else {
            return false;
        };

        if index < 4 {
            return false;
        }

        let name = tokens[..index - 3].join(" ");

        if name.is_empty() {
            return false;
        }

        let amount = format!("{} {}", tokens[index - 3], tokens[index - 2],);

        let speed = format!("{} {}", tokens[index - 1], tokens[index],);

        let eta = tokens.get(index + 1).copied().unwrap_or("").to_owned();

        let fraction = percent(line);
        if fraction.is_none() {
            return false;
        }

        if self.phase != "Synchronizing repositories" {
            self.phase("Downloading packages");
        }

        if name == "Total" || name.starts_with("Total (") {
            self.fraction = fraction;
            self.speed = speed;
            self.amount = amount;
            self.eta = eta;

            if let Some((current, total)) = counter(&name) {
                self.current = current;
                self.total = total;
            }
        } else {
            self.current_package = name.clone();
            self.record(
                &name,
                if fraction.is_some_and(|p| p >= 1.0) {
                    "Downloaded"
                } else {
                    "Downloading"
                },
            );

            if fraction.is_some_and(|p| p >= 1.0) {
                self.active.remove(&name);
            } else if self.active.contains_key(&name) || self.active.len() < 4096 {
                self.active.insert(
                    name.clone(),
                    Download {
                        name,
                        amount,
                        speed,
                        eta,
                        fraction,
                    },
                );
            }
        }

        true
    }

    fn curl_download(&mut self, line: &str) -> bool {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if self.phase == "Downloading sources"
            && !self.source_file.is_empty()
            && (9..=12).contains(&tokens.len())
            && tokens[..8].iter().all(|v| *v == "0")
            && tokens[8..tokens.len() - 1].iter().all(|v| v.contains(':'))
            && tokens.last() == Some(&"0")
        {
            self.fraction = None;
            self.current_package = self.source_file.clone();
            self.speed = "0 B/s".into();
            self.amount = "0 B / unknown".into();
            self.eta.clear();
            return true;
        }

        // Standard curl progress meter:
        //
        // % Total % Received % Xferd
        // Average Speed Download Upload
        // Time Total Spent Left Current Speed

        if tokens.len() != 12 {
            return false;
        }

        let Ok(value) = tokens[0].parse::<f32>() else {
            return false;
        };

        if !value.is_finite() || !(0.0..=100.0).contains(&value) {
            return false;
        }

        if [2, 4]
            .iter()
            .any(|&i| tokens[i].parse::<u32>().map_or(true, |v| v > 100))
            || ![8, 9, 10].iter().all(|&i| tokens[i].contains(':'))
            || ![1, 3, 5, 6, 7, 11].iter().all(|&i| {
                let t = tokens[i];
                !t.is_empty()
                    && t.chars().all(|c| {
                        c.is_ascii_digit() || matches!(c, '.' | 'k' | 'K' | 'M' | 'G' | 'T' | 'P')
                    })
            })
        {
            return false;
        }

        let speed = tokens[11];

        if !speed.chars().any(|c| c.is_ascii_digit()) {
            return false;
        }

        let source = self.phase == "Downloading sources"
            || (!self.build_package.is_empty() && self.phase != "Downloading packages");
        if self.phase != "Synchronizing repositories" {
            self.phase(if source {
                "Downloading sources"
            } else {
                "Downloading packages"
            });
        }
        self.active.clear();
        self.current = 0;
        self.total = 0;
        self.current_package = if !self.source_file.is_empty() && source {
            self.source_file.clone()
        } else if source {
            self.build_package.clone()
        } else {
            String::new()
        };
        self.fraction = Some(value / 100.0);
        self.amount = format!("{} / {}", tokens[3], tokens[1],);

        self.speed = if speed.chars().all(|c| c.is_ascii_digit()) {
            format!("{speed} B/s")
        } else {
            format!("{speed}/s")
        };

        self.eta = tokens[10].to_owned();

        true
    }

    fn installation(&mut self, line: &str) -> bool {
        let rest = after_counter(line);

        let mut words = rest.split_whitespace();

        let operation = words.next().unwrap_or("");

        if !matches!(
            operation,
            "installing" | "upgrading" | "reinstalling" | "downgrading" | "removing"
        ) {
            return false;
        }

        let package = words
            .next()
            .unwrap_or("")
            .trim_end_matches("...")
            .to_owned();

        if package.is_empty() {
            return false;
        }

        self.phase("Installing packages");

        self.current_package = package.clone();
        self.record(
            &package,
            if percent(line).is_some_and(|v| v >= 1.0) {
                "Package step complete"
            } else {
                operation
            },
        );

        if let Some((current, total)) = counter(line) {
            self.current = current;
            self.total = total;

            // Pacman reports the current package's progress.
            // Convert it into transaction package-count progress.
            if let Some(p) = percent(line) {
                self.fraction = Some((current.saturating_sub(1) as f32 + p) / total as f32);
            } else {
                self.fraction = Some(current.saturating_sub(1) as f32 / total as f32);
            }
        }

        true
    }

    fn plan_entries(&mut self, text: &str) {
        for entry in text.split_whitespace() {
            if self.pacman_plan.len() >= self.pacman_plan_expected {
                break;
            }
            // Pacman renders versioned package names, not an installed-package manifest.
            if valid_package(entry) && !self.pacman_plan.iter().any(|v| v == entry) {
                self.pacman_plan.push(entry.to_owned());
            }
        }
        self.collecting_plan = self.pacman_plan.len() < self.pacman_plan_expected;
    }

    fn handle_line(&mut self, raw_line: &str) {
        let line = raw_line.trim();

        if line.is_empty() {
            self.collecting_plan = false;
            return;
        }

        if let Some(rest) = line.strip_prefix("AURORA_OPERATION ") {
            let mut parts = rest.splitn(2, ' ');

            self.attempt = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);

            self.operation = parts.next().unwrap_or("").to_owned();

            return;
        }

        if let Some(rest) = line.strip_prefix("AURORA_DOWNLOAD_MODE ") {
            self.limited = rest.starts_with("limited");

            return;
        }

        if line.starts_with("AURORA_PACMAN_END ") {
            self.phase("Finalizing transaction");
            return;
        }

        let lower = line.to_ascii_lowercase();

        if let Some(rest) = line.trim_start_matches(":: ").strip_prefix("Packages (") {
            if let Some((count, items)) = rest.split_once(')') {
                if let Ok(count) = count.parse::<usize>() {
                    if (1..=4096).contains(&count) {
                        self.pacman_plan.clear();
                        self.pacman_plan_expected = count;
                        self.plan_entries(items);
                        return;
                    }
                }
            }
        }
        if self.collecting_plan {
            if (raw_line.starts_with(' ') || raw_line.starts_with('\t'))
                && line.split_whitespace().all(valid_package)
            {
                self.plan_entries(line);
                return;
            }
            self.collecting_plan = false;
        }

        // makepkg emits these explicit stage markers even when stdout is not a TTY.
        if let Some(rest) = line.strip_prefix("==> Making package:") {
            let next = rest.split_whitespace().next().unwrap_or("").to_owned();
            if self.build_package != next && !self.build_package.is_empty() {
                if let Some(status) = self.observed.get_mut(&self.build_package) {
                    if !matches!(
                        status.as_str(),
                        "Build finished"
                            | "Package step complete"
                            | "Package changes processed (not verified)"
                    ) && !status.starts_with("Last seen: ")
                    {
                        *status = format!("Last seen: {status}");
                    }
                }
            }
            self.build_package = next;
            self.source_file.clear();
            self.planned_size.clear();
            self.phase("Preparing AUR build");
            self.current_package = self.build_package.clone();
            self.record(&self.build_package.clone(), "Preparing build");
            return;
        }
        if let Some(rest) = line.strip_prefix("==> Finished making:") {
            let package = rest.split_whitespace().next().unwrap_or("").to_owned();
            self.phase("Build finished");
            self.current_package = package.clone();
            self.record(&package, "Build finished");
            if self.build_package == package {
                self.build_package.clear();
                self.source_file.clear();
            }
            return;
        }
        if line.starts_with("==>") {
            let phase = if lower.contains("retrieving sources") {
                Some("Downloading sources")
            } else if lower.contains("validating source") || lower.contains("verifying source") {
                Some("Verifying sources")
            } else if lower.contains("extracting sources") || lower.contains("starting prepare()") {
                Some("Preparing sources")
            } else if lower.contains("checking runtime dependencies")
                || lower.contains("checking buildtime dependencies")
                || lower.contains("installing missing dependencies")
            {
                Some("Resolving build dependencies")
            } else if lower.contains("starting build()") {
                Some("Building package")
            } else if lower.contains("starting check()") {
                Some("Running package tests")
            } else if lower.contains("starting package()")
                || lower.contains("creating package")
                || lower.contains("entering fakeroot")
                || lower.contains("tidying install")
            {
                Some("Packaging build")
            } else if lower.contains("finished making:") {
                Some("Build finished")
            } else {
                None
            };
            if let Some(phase) = phase {
                self.phase(phase);
                self.current_package = self.build_package.clone();
                self.record(&self.build_package.clone(), phase);
                if phase == "Build finished" {
                    self.build_package.clear();
                    self.source_file.clear();
                }
                return;
            }
        }
        if let Some(rest) = line.strip_prefix("-> Downloading ") {
            self.phase("Downloading sources");
            self.planned_size.clear();
            self.source_file = rest.trim_end_matches("...").to_owned();
            self.current_package = self.source_file.clone();
            self.fraction = None;
            self.speed.clear();
            self.amount.clear();
            self.eta.clear();
            return;
        }

        if lower.contains("total download size:") {
            self.planned_size = line
                .split_once(':')
                .map(|(_, rest)| rest.trim())
                .unwrap_or("")
                .to_owned();
        }

        if lower.contains("synchronizing package databases") {
            self.phase("Synchronizing repositories");
            return;
        }

        if lower.contains("resolving dependencies")
            || lower.contains("starting full system upgrade")
        {
            self.phase("Resolving dependencies");
            return;
        }

        if lower.contains("looking for conflicting packages") {
            self.phase("Checking dependencies");
            return;
        }

        if lower.contains("retrieving packages") {
            self.phase("Downloading packages");
            return;
        }

        if lower.contains("checking keys in keyring") {
            self.phase("Verifying signatures");

            self.fraction = percent(line);

            return;
        }

        if lower.contains("checking package integrity") {
            self.phase("Checking package integrity");

            self.fraction = percent(line);

            return;
        }

        if lower.contains("loading package files") {
            self.phase("Preparing package files");

            self.fraction = percent(line);

            return;
        }

        if lower.contains("checking for file conflicts") {
            self.phase("Checking file conflicts");

            self.fraction = percent(line);

            return;
        }

        if lower.contains("checking available disk space") {
            self.phase("Checking disk space");

            self.fraction = percent(line);

            return;
        }

        if lower.contains("running pre-transaction hooks") {
            self.phase("Pre-transaction hooks");
            return;
        }

        if lower.contains("running post-transaction hooks") {
            for status in self.observed.values_mut() {
                if matches!(
                    status.as_str(),
                    "installing" | "upgrading" | "reinstalling" | "downgrading" | "removing"
                ) {
                    *status = "Package changes processed (not verified)".into();
                }
            }
            self.phase("Post-transaction hooks");
            return;
        }

        if lower.contains("processing package changes") {
            self.phase("Installing packages");
            return;
        }

        if self.installation(line) {
            return;
        }

        // Download meters can resume after a nested pacman transaction in an AUR build.
        if self.native_download(line) || self.curl_download(line) {
            return;
        }

        if self.phase.contains("hooks") {
            if let Some((current, total)) = counter(line) {
                self.current = current;
                self.total = total;

                self.current_package = after_counter(line).to_owned();

                // Hook execution time is unpredictable.
                // Do not invent progress percentages.
                self.fraction = None;
            }

            return;
        }
    }

    #[cfg(test)]
    pub fn parse(raw: &str) -> Self {
        let clean = clean_terminal(raw);

        let mut progress = Self::default();

        for line in clean.lines() {
            progress.handle_line(line);
        }

        progress
    }
}

// ========================================
// DOWNLOAD SETTINGS
// ========================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DownloadSettings {
    parallel: u32,
    limit_kib: u32,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            parallel: 0,
            limit_kib: 0,
        }
    }
}

impl DownloadSettings {
    fn load() -> Self {
        let Ok(content) = fs::read_to_string(DOWNLOAD_CONFIG) else {
            return Self::default();
        };

        let mut fields = content.split_whitespace();

        let parallel = fields.next().and_then(|s| s.parse::<u32>().ok());

        let limit_kib = fields.next().and_then(|s| s.parse::<u32>().ok());

        match (parallel, limit_kib) {
            (Some(parallel), Some(limit_kib)) if parallel <= 32 && limit_kib <= 1_048_576 => Self {
                parallel,
                limit_kib,
            },

            _ => Self::default(),
        }
    }

    fn effective_parallel(self) -> Option<u32> {
        if self.limit_kib > 0 {
            Some(1)
        } else if self.parallel > 0 {
            Some(self.parallel)
        } else {
            None
        }
    }
}

// ========================================
// MIRROR COUNTRIES
// ========================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Country {
    code: String,
    name: String,
    mirrors: usize,
    https: usize,
}

#[derive(Debug, Deserialize)]
struct MirrorResponse {
    urls: Vec<Mirror>,
}

#[derive(Debug, Deserialize)]
struct Mirror {
    country: Option<String>,
    country_code: Option<String>,
    protocol: Option<String>,
    active: Option<bool>,
}

fn fetch_countries() -> Result<Vec<Country>, String> {
    let output = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "8",
            "--max-time",
            "25",
            MIRROR_API,
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(600)
            .collect());
    }

    let response: MirrorResponse =
        serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;

    let mut countries = BTreeMap::<String, Country>::new();

    for mirror in response.urls {
        if !mirror.active.unwrap_or(true) {
            continue;
        }

        let Some(code) = mirror.country_code else {
            continue;
        };

        let Some(name) = mirror.country else {
            continue;
        };

        let code = code.to_ascii_uppercase();

        if code.len() != 2 || !code.bytes().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }

        let country = countries.entry(code.clone()).or_insert(Country {
            code,
            name,
            mirrors: 0,
            https: 0,
        });

        country.mirrors += 1;

        if mirror.protocol.as_deref() == Some("https") {
            country.https += 1;
        }
    }

    let mut countries: Vec<Country> = countries.into_values().collect();

    countries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    if countries.is_empty() {
        return Err("The mirror service returned no countries".into());
    }

    let _ = write("mirror-countries.json", &countries);

    Ok(countries)
}

// ========================================
// UI CONTROLLER
// ========================================

pub struct TransferCenter {
    progress: Progress,

    settings: DownloadSettings,
    saved: DownloadSettings,

    settings_worker: Option<Receiver<Result<DownloadSettings, String>>>,

    settings_message: String,

    countries: Vec<Country>,

    country_worker: Option<Receiver<Result<Vec<Country>, String>>>,

    country_picker_open: bool,
    country_selected_only: bool,
    country_requested: bool,
    country_query: String,
    country_message: String,
    country_https_only: bool,
}

impl TransferCenter {
    pub fn new() -> Self {
        let settings = DownloadSettings::load();

        Self {
            progress: Progress::default(),

            settings,
            saved: settings,

            settings_worker: None,
            settings_message: String::new(),

            countries: read("mirror-countries.json"),

            country_worker: None,

            country_picker_open: false,
            country_selected_only: false,
            country_requested: false,
            country_query: String::new(),
            country_message: String::new(),
            country_https_only: true,
        }
    }

    pub fn busy(&self) -> bool {
        self.settings_worker.is_some()
    }

    pub fn observe_parsed(&mut self, progress: Progress) {
        self.progress = progress;
    }

    pub fn poll(&mut self) {
        match self.settings_worker.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(Ok(settings))) => {
                self.settings = settings;
                self.saved = settings;

                self.settings_message = "Download preferences applied.".into();

                self.settings_worker = None;
            }

            Some(Ok(Err(error))) => {
                self.settings_message = error;
                self.settings_worker = None;
            }

            Some(Err(TryRecvError::Disconnected)) => {
                self.settings_message = "Settings worker disconnected.".into();

                self.settings_worker = None;
            }

            _ => {}
        }

        match self.country_worker.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(Ok(countries))) => {
                self.countries = countries;

                self.country_message = format!("{} countries loaded", self.countries.len(),);

                self.country_worker = None;
            }

            Some(Ok(Err(error))) => {
                self.country_message = error;
                self.country_worker = None;
            }

            Some(Err(TryRecvError::Disconnected)) => {
                self.country_message = "Country worker disconnected.".into();

                self.country_worker = None;
            }

            _ => {}
        }
    }

    fn apply_settings(&mut self, ctx: egui::Context) {
        if self.busy() {
            return;
        }

        if !crate::admin::ready() {
            self.settings_message = "Update the administrator component in Settings first.".into();

            return;
        }

        let settings = self.settings;

        let (tx, rx) = mpsc::channel();

        self.settings_worker = Some(rx);

        self.settings_message = "Waiting for administrator authorization...".into();

        thread::spawn(move || {
            let result = (|| {
                let output = Command::new("/usr/bin/pkexec")
                    .arg("--disable-internal-agent")
                    .arg(crate::admin::HELPER)
                    .arg("download-settings")
                    .arg(settings.parallel.to_string())
                    .arg(settings.limit_kib.to_string())
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| e.to_string())?;

                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);

                    let stdout = String::from_utf8_lossy(&output.stdout);

                    return Err(format!("Authorization failed: {stderr} {stdout}")
                        .chars()
                        .take(1000)
                        .collect());
                }

                let actual = DownloadSettings::load();

                if actual != settings {
                    return Err("Applied configuration could not be verified.".into());
                }

                Ok(actual)
            })();

            let _ = tx.send(result);

            ctx.request_repaint();
        });
    }

    pub fn settings_ui(&mut self, ui: &mut Ui, transaction_busy: bool, administrator_busy: bool) {
        d::section(ui, "Download performance");

        d::setting(
            ui,
            "Parallel downloads",
            "Number of simultaneous package download streams.",
            |ui| {
                egui::ComboBox::from_id_salt("transfer-parallel")
                    .selected_text(if self.settings.parallel == 0 {
                        "System default".into()
                    } else {
                        self.settings.parallel.to_string()
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.settings.parallel, 0, "System default");

                        for value in 1..=32 {
                            ui.selectable_value(
                                &mut self.settings.parallel,
                                value,
                                value.to_string(),
                            );
                        }
                    });
            },
        );

        d::setting(
            ui,
            "Bandwidth limit",
            "0 means unlimited. Value in KiB per second.",
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut self.settings.limit_kib)
                        .range(0..=1_048_576)
                        .speed(128.0)
                        .suffix(" KiB/s"),
                );
            },
        );

        ui.horizontal_wrapped(|ui| {
            for (name, value) in [
                ("Unlimited", 0),
                ("1 MiB/s", 1024),
                ("5 MiB/s", 5120),
                ("10 MiB/s", 10240),
                ("25 MiB/s", 25600),
                ("50 MiB/s", 51200),
            ] {
                if d::chip(ui, name, self.settings.limit_kib == value) {
                    self.settings.limit_kib = value;
                }
            }
        });

        if self.settings.limit_kib > 0 {
            ui.label(
                RichText::new(
                    "Speed-limited mode uses one download stream. \
                     Package installation remains sequential.",
                )
                .color(d::palette(ui).warning),
            );
        }

        let effective = self.settings.effective_parallel();

        d::setting(
            ui,
            "Effective download streams",
            "For the selected transfer mode.",
            |ui| {
                ui.label(
                    effective
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "System configuration".into()),
                );
            },
        );

        d::setting(
            ui,
            "Package installation",
            "One coordinated Pacman transaction.",
            |ui| {
                d::caption(ui, "Sequential");
            },
        );

        let enabled = !transaction_busy && !administrator_busy && !self.busy();

        ui.horizontal_wrapped(|ui| {
            if d::action(
                ui,
                "Apply download preferences",
                true,
                enabled && self.settings != self.saved,
            )
            .clicked()
            {
                self.apply_settings(ui.ctx().clone());
            }

            if d::action(ui, "Reset", false, enabled).clicked() {
                self.settings = DownloadSettings::default();
            }

            if d::action(ui, "Reload", false, enabled).clicked() {
                self.settings = DownloadSettings::load();
                self.saved = self.settings;
            }

            if self.busy() {
                ui.spinner();
            }
        });

        if !self.settings_message.is_empty() {
            d::caption(ui, &self.settings_message);
        }

        d::caption(
            ui,
            "These preferences apply to Aurora's Pacman operations. \
             Other package managers retain their own settings.",
        );
    }

    fn refresh_countries(&mut self, ctx: egui::Context) {
        if self.country_worker.is_some() {
            return;
        }

        self.country_requested = true;

        let (tx, rx) = mpsc::channel();

        self.country_worker = Some(rx);

        self.country_message = "Loading official mirror locations...".into();

        thread::spawn(move || {
            let _ = tx.send(fetch_countries());

            ctx.request_repaint();
        });
    }

    pub fn countries_ui(&mut self, ui: &mut Ui, selected: &mut String) {
        d::section(ui, "Mirror locations");

        if !self.country_requested {
            self.refresh_countries(ui.ctx().clone());
        }

        let mut chosen: Vec<String> = selected
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        let mut changed = false;

        // =====================================
        // CURRENT SELECTION
        // =====================================

        d::panel(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                d::icon(ui, d::Icon::Globe, d::palette(ui).muted);

                ui.label(
                    RichText::new(if chosen.is_empty() {
                        "Worldwide".to_owned()
                    } else {
                        format!("{} countries selected", chosen.len())
                    })
                    .size(15.0)
                    .strong(),
                );
            });

            if chosen.is_empty() {
                d::caption(
                    ui,
                    "Use the fastest eligible HTTPS mirrors \
                     without a country restriction.",
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    for item in chosen.clone().into_iter().take(8) {
                        let name = self
                            .countries
                            .iter()
                            .find(|country| country_matches(country, &item))
                            .map(|country| country.name.as_str())
                            .unwrap_or(&item);

                        let response = ui.button(format!("{name} ×"));

                        if response.on_hover_text("Remove this country").clicked() {
                            chosen.retain(|value| !value.eq_ignore_ascii_case(&item));

                            changed = true;
                        }
                    }

                    if chosen.len() > 8 {
                        d::caption(ui, format!("+{} more", chosen.len() - 8));
                    }
                });
            }

            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                if d::action(ui, "Choose countries", true, true).clicked() {
                    self.country_picker_open = true;
                    self.country_query.clear();
                    self.country_selected_only = false;
                }

                if d::action(ui, "Worldwide", false, !chosen.is_empty()).clicked() {
                    chosen.clear();
                    changed = true;
                }
            });
        });

        if self.country_worker.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();

                d::caption(ui, "Loading mirror locations...");
            });
        }

        d::caption(
            ui,
            format!(
                "{} locations available · HTTPS ranking",
                self.countries.len(),
            ),
        );

        d::caption(
            ui,
            "Country filters apply to Arch mirrors. \
             CachyOS uses its native mirror-ranking utility.",
        );

        // =====================================
        // INDEPENDENT PICKER WINDOW
        // =====================================

        if self.country_picker_open {
            let ctx = ui.ctx().clone();

            let screen = ctx.screen_rect();

            let width = (screen.width() - 56.0).clamp(180.0, 560.0);

            let list_height = (screen.height() - 300.0).clamp(100.0, 310.0);

            let mut open = true;
            let mut done = false;
            let mut refresh = false;

            egui::Window::new("Choose countries")
                .id(egui::Id::new("aurora-country-picker-v6"))
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .default_width(width)
                .resizable(false)
                .collapsible(false)
                .open(&mut open)
                .show(&ctx, |ui| {
                    ui.set_max_width(width);
                    ui.set_min_width(width);

                    ui.label(RichText::new("Mirror locations").size(18.0).strong());

                    d::caption(
                        ui,
                        "Select countries by name. \
                         No country codes are required.",
                    );

                    ui.add_space(6.0);

                    ui.add(
                        TextEdit::singleline(&mut self.country_query)
                            .desired_width(d::remaining(ui) - 4.0)
                            .hint_text("Search by country name or code..."),
                    );

                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.country_selected_only, "Selected only");

                        ui.checkbox(&mut self.country_https_only, "HTTPS available");

                        if d::action(ui, "Refresh", false, self.country_worker.is_none()).clicked()
                        {
                            refresh = true;
                        }

                        if self.country_worker.is_some() {
                            ui.spinner();
                        }
                    });

                    d::divider(ui);

                    // =============================
                    // QUICK SELECTION
                    // =============================

                    if !self.country_selected_only && self.country_query.trim().is_empty() {
                        d::caption(ui, "Quick selection");

                        ui.horizontal_wrapped(|ui| {
                            for code in ["DE", "NL", "FI", "FR", "PL", "SE", "US", "GB"] {
                                let Some(country) = self
                                    .countries
                                    .iter()
                                    .find(|c| c.code == code && c.https > 0)
                                else {
                                    continue;
                                };

                                let checked =
                                    chosen.iter().any(|value| country_matches(country, value));

                                if d::chip(ui, &country.name, checked) {
                                    if checked {
                                        chosen.retain(|value| !country_matches(country, value));
                                    } else {
                                        chosen.push(country.code.clone());
                                    }

                                    changed = true;
                                }
                            }
                        });

                        d::divider(ui);
                    }

                    // =============================
                    // FILTERED COUNTRY LIST
                    // =============================

                    let query = self.country_query.trim().to_lowercase();

                    let visible: Vec<&Country> = self
                        .countries
                        .iter()
                        .filter(|country| {
                            let checked =
                                chosen.iter().any(|value| country_matches(country, value));

                            // A previously selected country
                            // remains visible and removable,
                            // even if its HTTPS mirrors disappear.
                            (!self.country_https_only || country.https > 0 || checked)
                                && (!self.country_selected_only || checked)
                                && (query.is_empty()
                                    || country.name.to_lowercase().contains(&query)
                                    || country.code.to_lowercase().contains(&query))
                        })
                        .collect();

                    ui.horizontal_wrapped(|ui| {
                        d::caption(ui, format!("{} locations", visible.len()));

                        d::right(ui, |ui| {
                            d::caption(ui, "Active HTTPS mirrors");
                        });
                    });

                    if visible.is_empty() {
                        d::caption(
                            ui,
                            if self.countries.is_empty() {
                                "Mirror list unavailable. \
                                 Try refreshing."
                            } else {
                                "No countries match your filters."
                            },
                        );
                    }

                    egui::ScrollArea::vertical()
                        .id_salt("country-picker-independent")
                        .max_height(list_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for country in visible {
                                ui.push_id(&country.code, |ui| {
                                    let mut checked =
                                        chosen.iter().any(|value| country_matches(country, value));

                                    let available = country.https > 0 || checked;

                                    let row_width = (d::remaining(ui) - 4.0).max(1.0);

                                    let label_width = (row_width * 0.69).max(1.0);

                                    let label = format!("{} · {}", country.name, country.code,);

                                    ui.horizontal_top(|ui| {
                                        ui.allocate_ui_with_layout(
                                            egui::vec2(label_width, 24.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.set_min_width(label_width);

                                                ui.set_max_width(label_width);

                                                let response = ui.add_enabled(
                                                    available,
                                                    egui::Checkbox::new(&mut checked, label),
                                                );

                                                if response.changed() {
                                                    chosen.retain(|value| {
                                                        !country_matches(country, value)
                                                    });

                                                    if checked {
                                                        chosen.push(country.code.clone());
                                                    }

                                                    changed = true;
                                                }
                                            },
                                        );

                                        d::right(ui, |ui| {
                                            let p = d::palette(ui);

                                            ui.label(
                                                RichText::new(if country.https == 0 {
                                                    "Unavailable".into()
                                                } else {
                                                    country.https.to_string()
                                                })
                                                .size(12.0)
                                                .color(if country.https == 0 {
                                                    p.muted
                                                } else {
                                                    p.secondary
                                                }),
                                            );
                                        });
                                    });

                                    d::divider(ui);
                                });
                            }
                        });

                    // =============================
                    // PICKER FOOTER
                    // =============================

                    if !self.country_message.is_empty() {
                        d::caption(ui, &self.country_message);
                    }

                    d::divider(ui);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(if chosen.is_empty() {
                                "Worldwide".into()
                            } else {
                                format!("{} selected", chosen.len(),)
                            })
                            .strong(),
                        );

                        if d::action(ui, "Clear selection", false, !chosen.is_empty()).clicked() {
                            chosen.clear();

                            self.country_selected_only = false;

                            changed = true;
                        }

                        d::right(ui, |ui| {
                            if d::action(ui, "Done", true, true).clicked() {
                                done = true;
                            }
                        });
                    });

                    d::caption(ui, "Use Save changes in Aurora to apply your selection.");
                });

            if refresh {
                self.refresh_countries(ctx.clone());
            }

            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                done = true;
            }

            self.country_picker_open = open && !done;
        }

        // Do not change persisted preferences merely
        // because the user opened the Mirrors page.

        if changed {
            let mut normalized = Vec::<String>::new();

            for value in chosen {
                let code = self
                    .countries
                    .iter()
                    .find(|country| country_matches(country, &value))
                    .map(|country| country.code.clone())
                    .unwrap_or(value);

                if !normalized
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&code))
                {
                    normalized.push(code);
                }
            }

            normalized.sort_unstable();

            *selected = normalized.join(",");
        }
    }

    /// Fixed-height status for the existing header. No package list or separate panel.
    pub fn compact_ui(&self, ui: &mut Ui, state: &State) {
        let line = self.progress.compact_label(state);
        let p = d::palette(ui);
        let single = if self.progress.active.len() == 1 {
            self.progress.active.values().next()
        } else {
            None
        };
        if self.progress.matches_state(state) && ui.available_width() >= 360.0 {
            if let Some(f) = self
                .progress
                .fraction
                .or_else(|| single.and_then(|v| v.fraction))
            {
                if f.is_finite() {
                    ui.add(
                        egui::ProgressBar::new(f.clamp(0.0, 1.0))
                            .desired_width(56.0)
                            .desired_height(5.0)
                            .fill(p.accent),
                    );
                }
            }
        }
        ui.add(egui::Label::new(RichText::new(&line).size(12.0).color(p.secondary)).truncate())
            .on_hover_text(line);
    }

    pub fn activity_ui(&self, ui: &mut Ui, state: &State) {
        if !state.busy {
            return;
        }
        egui::CollapsingHeader::new("Current operation")
            .default_open(true)
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("activity-transaction-monitor")
                    .max_height(240.0)
                    .show(ui, |ui| self.progress.render(ui, state, true, false));
            });
    }
}

impl Progress {
    fn observation_label(&self, name: &str) -> String {
        let Some(status) = self.observed.get(name) else {
            return "Not yet observed".into();
        };
        let current = name == self.current_package
            || name == self.build_package
            || self.active.contains_key(name);
        let terminal = matches!(
            status.as_str(),
            "Build finished"
                | "Downloaded"
                | "Package step complete"
                | "Package changes processed (not verified)"
        );
        if current || terminal || status.starts_with("Last seen: ") {
            status.clone()
        } else {
            format!("Last seen: {status}")
        }
    }

    fn compact_label(&self, state: &State) -> String {
        if !self.matches_state(state) || self.phase.is_empty() {
            return state.status.clone();
        }
        let mut parts = vec![self.phase.clone()];
        let current = if self.phase == "Downloading sources" && !self.build_package.is_empty() {
            &self.build_package
        } else {
            &self.current_package
        };
        if !current.is_empty() {
            parts.push(current.clone());
        }
        let single = if self.active.len() == 1 {
            self.active.values().next()
        } else {
            None
        };
        if let Some(f) = self.fraction.or_else(|| single.and_then(|v| v.fraction)) {
            if f.is_finite() {
                parts.push(format!("{:.0}% (step/file)", f.clamp(0.0, 1.0) * 100.0));
            }
        }
        if self.phase.contains("Downloading") || self.phase == "Synchronizing repositories" {
            let speed = if self.speed.is_empty() {
                single.map(|v| v.speed.as_str()).unwrap_or("")
            } else {
                &self.speed
            };
            let eta = if self.eta.is_empty() {
                single.map(|v| v.eta.as_str()).unwrap_or("")
            } else {
                &self.eta
            };
            let amount = if self.amount.is_empty() {
                single.map(|v| v.amount.as_str()).unwrap_or("")
            } else {
                &self.amount
            };
            if !speed.is_empty() {
                parts.push(speed.to_owned());
            }
            if !amount.is_empty() {
                parts.push(amount.to_owned());
            }
            if !eta.is_empty() && eta != "--:--:--" {
                parts.push(format!("ETA {eta}"));
            }
        }
        parts.join(" · ")
    }

    pub fn render(&self, ui: &mut Ui, state: &State, details: bool, compact: bool) {
        if !state.busy {
            return;
        }
        let valid = self.matches_state(state);
        let p = d::palette(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            let phase = if valid && !self.phase.is_empty() {
                self.phase.as_str()
            } else {
                state.status.as_str()
            };
            ui.label(RichText::new(phase).size(15.0).strong());
            if valid {
                if let Some(f) = self.fraction {
                    ui.label(format!("{:.0}%", f * 100.0));
                }
            }
        });
        if !valid {
            d::caption(ui, "Waiting for phase details from the worker");
            return;
        }
        if self.phase.is_empty() {
            d::caption(ui, "Waiting for tool output");
        }
        if !self.current_package.is_empty() {
            ui.label(format!("Current: {}", self.current_package));
        }
        if self.total > 0 {
            d::caption(ui, format!("Step: {} / {}", self.current, self.total));
        }
        if let Some(f) = self.fraction {
            ui.add(
                egui::ProgressBar::new(f.clamp(0.0, 1.0))
                    .desired_height(5.0)
                    .fill(p.accent),
            );
            d::caption(
                ui,
                if self.phase == "Installing packages" {
                    "Package-count progress for this step"
                } else if self.active.is_empty() || self.limited {
                    "Reported progress (may be per file)"
                } else {
                    "Reported download progress"
                },
            );
        }
        if self.phase.contains("Downloading") || self.phase == "Synchronizing repositories" {
            if self.current_package.is_empty() && self.active.is_empty() {
                d::caption(ui, "Current file name not reported by the tool");
            }
            let single = if self.active.len() == 1 {
                self.active.values().next()
            } else {
                None
            };
            let speed = if self.speed.is_empty() {
                single.map(|v| v.speed.as_str()).unwrap_or("—")
            } else {
                &self.speed
            };
            let amount = if self.amount.is_empty() {
                single.map(|v| v.amount.as_str()).unwrap_or("—")
            } else {
                &self.amount
            };
            let eta = if self.eta.is_empty() {
                single.map(|v| v.eta.as_str()).unwrap_or("—")
            } else {
                &self.eta
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Rate: {speed}"));
                ui.label(format!("Received: {amount}"));
                ui.label(format!("Download ETA: {eta}"));
            });
            if !self.planned_size.is_empty() {
                d::caption(ui, format!("Planned download: {}", self.planned_size));
            }
        } else if self.phase == "Installing packages" {
            if let (Some(rate), Some(eta)) = (self.install_rate, self.install_eta) {
                d::caption(ui, format!("Observed average: {:.1} packages/min · estimated step remaining: {}m {:02}s", rate * 60.0, eta / 60, eta % 60));
            } else {
                d::caption(
                    ui,
                    "Installation rate and ETA: waiting for enough package-count samples",
                );
            }
        } else {
            d::caption(ui, "Total remaining time: unavailable from package tool");
        }
        if details {
            if !self.active.is_empty() {
                d::caption(ui, "Active downloads");
                ScrollArea::vertical()
                    .id_salt("transaction-downloads")
                    .max_height(if compact { 85.0 } else { 100.0 })
                    .show(ui, |ui| {
                        for v in self.active.values() {
                            ui.label(&v.name);
                            d::caption(ui, format!("{} · {} · {}", v.amount, v.speed, v.eta));
                            if let Some(f) = v.fraction {
                                ui.add(
                                    egui::ProgressBar::new(f).desired_height(3.0).fill(p.accent),
                                );
                            }
                        }
                    });
            }
            if !self.targets.is_empty() || !self.pacman_plan.is_empty() || !self.observed.is_empty()
            {
                d::caption(
                    ui,
                    format!(
                        "{} AUR targets · {} observed package/file entries",
                        self.targets.len(),
                        self.observed.len()
                    ),
                );
                if self.pacman_plan_expected > 0 {
                    d::caption(
                        ui,
                        format!(
                            "Pacman plan: {} / {} entries reported",
                            self.pacman_plan.len(),
                            self.pacman_plan_expected
                        ),
                    );
                }
                ScrollArea::vertical()
                    .id_salt("transaction-packages")
                    .max_height(if compact { 82.0 } else { 95.0 })
                    .show(ui, |ui| {
                        for name in &self.targets {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(name);
                                d::caption(ui, self.observation_label(name));
                            });
                        }
                        for name in &self.pacman_plan {
                            if !self.targets.contains(name) {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(name);
                                    d::caption(ui, "Reported plan");
                                });
                            }
                        }
                        for name in self.observed.keys() {
                            if !self.targets.contains(name) {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(name);
                                    d::caption(ui, self.observation_label(name));
                                });
                            }
                        }
                    });
            }
        }
    }
}

// ========================================
// UNIT TESTS
// ========================================

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn v31_stale_build_is_not_active() {
        let p = Progress::parse("==> Making package: android-apktool 1-1\n==> Starting build()...\n==> Making package: burpsuite 2-1\n==> Retrieving sources...\n");
        assert_eq!(
            p.observed.get("android-apktool").unwrap(),
            "Last seen: Building package"
        );
        assert_eq!(p.current_package, "burpsuite");
        assert_eq!(p.observed.get("burpsuite").unwrap(), "Downloading sources");
    }
    #[test]
    fn v31_historical_status_is_not_live() {
        let mut p = Progress::default();
        p.record("old", "Building package");
        p.current_package = "new".into();
        assert_eq!(p.observation_label("old"), "Last seen: Building package");
        assert_eq!(p.observation_label("unknown"), "Not yet observed");
    }
    #[test]
    fn v31_explicit_build_completion() {
        let p = Progress::parse("==> Making package: foo 1-1\n==> Starting build()...\n==> Finished making: foo 1-1\n==> Making package: bar 1-1\n");
        assert_eq!(p.observed.get("foo").unwrap(), "Build finished");
    }
    #[test]
    fn v31_counterless_installation_hooks() {
        let p = Progress::parse(":: Processing package changes...\nupgrading bottles...\n:: Running post-transaction hooks...\n");
        assert_eq!(
            p.observed.get("bottles").unwrap(),
            "Package changes processed (not verified)"
        );
    }
    #[test]
    fn v31_zero_download_has_no_fake_eta() {
        let p = Progress::parse("==> Making package: fvs2 1-1\n==> Retrieving sources...\n -> Downloading fvs2.tar.gz...\n 0 0 0 0 0 0 0 0 0\n");
        assert_eq!(p.phase, "Downloading sources");
        assert_eq!(p.speed, "0 B/s");
        assert!(p.fraction.is_none() && p.eta.is_empty());
    }
    #[test]
    fn v31_compact_header_does_not_wrap() {
        let ctx = egui::Context::default();
        let state = State {
            busy: true,
            last_attempt: 8,
            status: "AUR".into(),
            ..Default::default()
        };
        let mut center = TransferCenter::new();
        center.progress = Progress::start(8, "AUR", vec![]);
        center.progress.phase = "Downloading sources".into();
        center.progress.current_package = "very-long-package-name-".repeat(30);
        center.progress.fraction = Some(0.5);
        for width in [320.0, 900.0] {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 240.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let row = ui.horizontal(|ui| {
                            ui.label("Overview");
                            d::right(ui, |ui| {
                                let _ = ui.small_button("Activity");
                                center.compact_ui(ui, &state);
                            });
                        });
                        assert!(
                            row.response.rect.height() <= 50.0,
                            "header wrapped: {}",
                            row.response.rect.height()
                        );
                    });
                },
            );
        }
    }
    #[test]
    fn v31_compact_identity() {
        let mut p = Progress::start(8, "AUR", vec![]);
        p.observe_at("==> Making package: foo 1-1", 1);
        let mut state = State {
            busy: true,
            last_attempt: 8,
            status: "AUR".into(),
            ..Default::default()
        };
        assert!(p.compact_label(&state).contains("foo"));
        state.last_attempt = 9;
        assert_eq!(p.compact_label(&state), "AUR");
    }

    #[test]
    fn strip_terminal_codes() {
        assert_eq!(
            clean_terminal("\x1b[2Klinux 50%\rlinux 100%\r\n"),
            "linux 50%\nlinux 100%\n",
        );
    }

    #[test]
    fn parse_progress_percentage() {
        assert_eq!(percent("linux [########] 75%"), Some(0.75),);

        assert_eq!(percent("unknown"), None);
        assert_eq!(percent("500%"), None);
    }

    #[test]
    fn parse_package_counter() {
        assert_eq!(counter("( 12/ 30) upgrading mesa"), Some((12, 30)),);

        assert_eq!(counter("(1/0)"), None);
    }

    #[test]
    fn package_installation_progress() {
        let p = Progress::parse(
            ":: Processing package changes...\n\
             (3/10) upgrading mesa [#####] 50%\n",
        );

        assert_eq!(p.current_package, "mesa");
        assert_eq!(p.phase, "Installing packages");
        assert_eq!(p.current, 3);
        assert_eq!(p.total, 10);

        assert!((p.fraction.unwrap() - 0.25).abs() < 0.001);
    }

    #[test]
    fn parallel_downloads() {
        let p = Progress::parse(
            ":: Retrieving packages...\n\
             linux 10.0 MiB 5.0 MiB/s 00:02 [##] 40%\r\
             mesa 8.0 MiB 3.0 MiB/s 00:04 [##] 20%\r\
             Total (0/2) 18.0 MiB 8.0 MiB/s 00:06 [##] 30%\n",
        );

        assert_eq!(p.active.len(), 2);
        assert_eq!(p.speed, "8.0 MiB/s");
        assert_eq!(p.fraction, Some(0.30));
    }

    #[test]
    fn completed_download_removed() {
        let p = Progress::parse(
            ":: Retrieving packages...\n\
             linux 10.0 MiB 5.0 MiB/s 00:02 [##] 40%\r\
             linux 25.0 MiB 5.0 MiB/s 00:00 [##] 100%\n",
        );

        assert!(p.active.is_empty());
    }

    #[test]
    fn clear_downloads_on_installation() {
        let p = Progress::parse(
            ":: Retrieving packages...\n\
             mesa 8.0 MiB 3.0 MiB/s 00:04 [##] 20%\n\
             :: Processing package changes...\n\
             (1/2) upgrading mesa [##] 100%\n",
        );

        assert!(p.active.is_empty());
        assert!(p.speed.is_empty());
        assert_eq!(p.fraction, Some(0.5));
    }

    #[test]
    fn bandwidth_limit_uses_one_stream() {
        let settings = DownloadSettings {
            parallel: 16,
            limit_kib: 10240,
        };

        assert_eq!(settings.effective_parallel(), Some(1),);
    }

    #[test]
    fn unlimited_uses_selected_streams() {
        let settings = DownloadSettings {
            parallel: 16,
            limit_kib: 0,
        };

        assert_eq!(settings.effective_parallel(), Some(16),);
    }

    #[test]
    fn parse_curl_progress() {
        let p = Progress::parse(
            "AURORA_DOWNLOAD_MODE limited\n\
             25 100M 25 25M 0 0 5M 0 0:20 0:05 0:15 5M\n",
        );

        assert_eq!(p.fraction, Some(0.25));
        assert_eq!(p.speed, "5M/s");
        assert_eq!(p.eta, "0:15");
    }

    #[test]
    fn preserve_transaction_identity() {
        let p = Progress::parse(
            "AURORA_OPERATION 12345 Full system upgrade\n\
             :: Retrieving packages...\n",
        );

        assert_eq!(p.attempt, 12345);
        assert_eq!(p.operation, "Full system upgrade");
    }

    #[test]
    fn aur_curl_after_hooks() {
        let p = Progress::parse(":: Running post-transaction hooks...\n(2/2) Checking which packages need to be rebuilt\n27 164.1M 27 44.92M 0 0 1.33M 0 02:03 00:33 01:30 1.76M\n");
        assert_eq!(p.phase, "Downloading packages");
        assert_eq!(p.fraction, Some(0.27));
        assert_eq!(p.eta, "01:30");
        assert_eq!(p.speed, "1.76M/s");
        assert_eq!(p.total, 0);
    }

    #[test]
    fn build_after_download_has_no_fake_eta() {
        let p = Progress::parse("==> Making package: example 1.0-1\n==> Retrieving sources...\n  -> Downloading source.tar.gz...\n25 100M 25 25M 0 0 5M 0 0:20 0:05 0:15 5M\n==> Starting build()...\n");
        assert_eq!(p.phase, "Building package");
        assert_eq!(p.current_package, "example");
        assert!(p.speed.is_empty() && p.eta.is_empty() && p.fraction.is_none());
    }

    #[test]
    fn native_download_after_hooks() {
        let p = Progress::parse(":: Running post-transaction hooks...\n(2/2) hook\nmesa 8.0 MiB 3.0 MiB/s 00:04 [##] 20%\n");
        assert_eq!(p.phase, "Downloading packages");
        assert_eq!(p.active.len(), 1);
        assert_eq!(p.total, 0);
    }

    #[test]
    fn installation_rate_is_measured_and_phase_scoped() {
        let mut p = Progress::start(8, "AUR", Vec::new());
        p.observe_at("(1/4) upgrading one [#] 100%", 1000);
        assert_eq!(p.install_rate, None);
        p.observe_at("(2/4) upgrading two [#] 100%", 3000);
        assert_eq!(p.install_rate, Some(0.5));
        assert_eq!(p.install_eta, Some(4));
        p.observe_at(":: Running post-transaction hooks...", 4000);
        assert_eq!(p.install_eta, None);
        p.observe_at("AURORA_OPERATION 1 fake", 5000);
        assert_eq!(p.attempt, 8);
        assert_eq!(p.operation, "AUR");
    }

    #[test]
    fn pacman_plan_is_explicit_and_not_an_installation_claim() {
        let p = Progress::parse("Packages (3) foo-1-1 bar-2-1\n   baz-3-1\nTotal Download Size: 100 MiB\n:: Retrieving packages...\n");
        assert_eq!(p.pacman_plan, vec!["foo-1-1", "bar-2-1", "baz-3-1"]);
        assert_eq!(p.pacman_plan_expected, 3);
        assert!(p.observed.is_empty());
        assert_eq!(p.planned_size, "100 MiB");
    }

    #[test]
    fn synchronization_meter_preserves_phase() {
        let p = Progress::parse(
            ":: Synchronizing package databases...\ncore 10.0 MiB 5.0 MiB/s 00:02 [##] 40%\n",
        );
        assert_eq!(p.phase, "Synchronizing repositories");
    }

    #[test]
    fn snapshot_identity_and_roundtrip() {
        let p = Progress::start(8, "AUR", vec!["example".into()]);
        let p: Progress = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        let mut state = State {
            busy: true,
            last_attempt: 8,
            status: "AUR".into(),
            ..Default::default()
        };
        assert!(p.matches_state(&state));
        state.last_attempt = 9;
        assert!(!p.matches_state(&state));
        assert_eq!(p.targets, vec!["example".to_owned()]);
    }

    #[test]
    fn hooks_have_no_fake_progress() {
        let p = Progress::parse(
            ":: Running post-transaction hooks...\n\
             (2/5) Updating linux initcpios...\n",
        );

        assert_eq!(p.phase, "Post-transaction hooks");
        assert_eq!(p.current, 2);
        assert_eq!(p.total, 5);
        assert_eq!(p.fraction, None);
    }
}

fn country_matches(country: &Country, value: &str) -> bool {
    country.code.eq_ignore_ascii_case(value.trim())
        || country.name.eq_ignore_ascii_case(value.trim())
}

#[cfg(test)]
mod country_picker_tests {
    use super::*;

    #[test]
    fn matches_country_names_and_codes() {
        let country = Country {
            code: "DE".into(),
            name: "Germany".into(),
            mirrors: 15,
            https: 12,
        };

        assert!(country_matches(&country, "DE"));
        assert!(country_matches(&country, "de"));
        assert!(country_matches(&country, " Germany "));
        assert!(!country_matches(&country, "FR"));
    }
}
