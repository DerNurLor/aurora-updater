use super::*;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use std::collections::{BTreeMap, BTreeSet};

use std::time::{Duration, Instant};

const MAX_PLAN_REQUESTS: usize = 40;
const MAX_TARGETS: usize = 512;
const MAX_PLAN_SECONDS: u64 = 300;

const RPC_URL: &str = "https://aur.archlinux.org/rpc/v5/info";

type ResolveResult<T> = Result<T, String>;

// ==========================================
// DATA TYPES
// ==========================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Report {
    timestamp: String,

    network: Vec<String>,
    database_baseline: Vec<Vec<String>>,
    database_post: Vec<Vec<String>>,
    expected_versions: BTreeMap<String, String>,
    projection_requests: usize,
    post_check: Value,

    requested: Vec<String>,

    pub(super) accepted: Vec<String>,

    blocked: BTreeMap<String, String>,

    unresolved: BTreeMap<String, String>,

    installed_confirmed: Vec<String>,

    pending_after: Vec<String>,

    final_plan: Vec<String>,

    graph: Value,

    plan_requests: usize,

    installation_started: bool,

    installation_succeeded: bool,

    verification_succeeded: bool,

    error: String,
}

#[derive(Debug, Clone, Default)]
struct Plan {
    raw: Vec<String>,

    issues: Vec<String>,

    aur: BTreeSet<String>,

    repo: BTreeSet<String>,
}

#[derive(Debug)]
struct UpdateList {
    names: Vec<String>,
    rows: Vec<String>,
}

struct Budget {
    calls: usize,
    started: Instant,
}

impl Budget {
    fn new() -> Self {
        Self {
            calls: 0,
            started: Instant::now(),
        }
    }

    fn next_timeout(&mut self) -> ResolveResult<u64> {
        if self.calls >= MAX_PLAN_REQUESTS {
            return Err("Dependency planning request limit reached".into());
        }

        let elapsed = self.started.elapsed().as_secs();

        let remaining = MAX_PLAN_SECONDS.saturating_sub(elapsed);

        if remaining < 2 {
            return Err("Dependency planning time limit reached".into());
        }

        self.calls += 1;

        Ok(remaining.min(50))
    }
}

// ==========================================
// ERROR CLASSIFICATION
// ==========================================

fn transient(message: &str) -> bool {
    let message = message.to_ascii_lowercase();

    [
        "error sending request",
        "connection closed",
        "connection reset",
        "connection refused",
        "timed out",
        "timeout",
        "temporary failure",
        "unexpected eof",
        "could not resolve",
        "failed to connect",
        "network is unreachable",
        "http 429",
        "http 502",
        "http 503",
        "http 504",
        "returned error: 429",
        "returned error: 502",
        "returned error: 503",
        "returned error: 504",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
}

fn diagnostic(text: &str) -> String {
    text.trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(*c, '\n' | '\t'))
        .take(1800)
        .collect()
}

fn combined_output(output: &Output) -> String {
    format!("{}\n{}", output.stdout, output.stderr,)
}

pub(super) fn command_error(title: &str, status: &str) -> String {
    let output = progress_tail();

    let lines: Vec<&str> = output.lines().collect();

    let details: Vec<String> = lines
        .iter()
        .rev()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();

            [
                "error",
                "failed",
                "fatal",
                "denied",
                "unable",
                "conflict",
                "no space left",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
        })
        .take(3)
        .map(|line| diagnostic(line))
        .collect();

    if details.is_empty() {
        format!("{title}: {status}. See Activity for details.")
    } else {
        format!("{title}: {status}\n{}", details.join("\n"))
    }
}

// ==========================================
// NETWORK AND RPC
// ==========================================

fn rpc_request(names: &[String], ipv4: bool, ipv6: bool) -> ResolveResult<Vec<Value>> {
    let mut args = vec![
        "-q".to_owned(),
        "--fail".to_owned(),
        "--silent".to_owned(),
        "--show-error".to_owned(),
        "--connect-timeout".to_owned(),
        "4".to_owned(),
        "--max-time".to_owned(),
        "15".to_owned(),
        "--retry".to_owned(),
        "2".to_owned(),
        "--retry-max-time".to_owned(),
        "10".to_owned(),
        "--max-filesize".to_owned(),
        "2097152".to_owned(),
        "--proto".to_owned(),
        "=https".to_owned(),
        "--get".to_owned(),
    ];

    if ipv4 {
        args.push("-4".into());
        args.push("--http1.1".into());
    }

    if ipv6 {
        args.push("-6".into());
    }

    for name in names {
        if !valid_package(name) {
            return Err(format!("Invalid RPC package name: {name}"));
        }

        args.push("--data-urlencode".into());
        args.push(format!("arg[]={name}"));
    }

    args.push(RPC_URL.into());

    let refs: Vec<&str> = args.iter().map(String::as_str).collect();

    let output = capture("/usr/bin/curl", &refs, 20)?;

    if output.code != 0 {
        return Err(format!(
            "AUR RPC: curl exit {}: {}",
            output.code,
            diagnostic(&output.stderr),
        ));
    }

    let value: Value =
        serde_json::from_str(&output.stdout).map_err(|e| format!("Invalid AUR RPC JSON: {e}"))?;

    if value["version"].as_u64() != Some(5) {
        return Err("Unexpected AUR RPC version".into());
    }

    if value["type"].as_str() == Some("error") {
        return Err(format!("AUR RPC error: {}", value["error"]));
    }

    if value["type"].as_str() != Some("multiinfo") {
        return Err("Unexpected AUR RPC response type".into());
    }

    let results = value["results"]
        .as_array()
        .ok_or("Missing AUR RPC results")?;

    if value["resultcount"].as_u64() != Some(results.len() as u64) {
        return Err("Incomplete AUR RPC response".into());
    }

    Ok(results.clone())
}

fn rpc_info(names: &[String], prefer_ipv4: bool) -> ResolveResult<(Vec<Value>, String)> {
    let first = rpc_request(names, prefer_ipv4, false);

    match first {
        Ok(values) => Ok((
            values,
            if prefer_ipv4 {
                "IPv4 / HTTP 1.1".into()
            } else {
                "Default HTTPS".into()
            },
        )),

        Err(first_error) => {
            crate::shutdown::scan_delay(Duration::from_secs(2));

            rpc_request(names, true, false)
                .map(|values| (values, "IPv4 / HTTP 1.1 fallback".into()))
                .map_err(|second_error| {
                    format!(
                        "AUR unreachable. \
                     Initial request: {first_error}; \
                     IPv4 fallback: {second_error}"
                    )
                })
        }
    }
}

fn probe() -> ResolveResult<String> {
    let names = vec!["paru".to_owned()];

    let (results, transport) = rpc_info(&names, false)?;

    if !results
        .iter()
        .any(|value| value["Name"].as_str() == Some("paru"))
    {
        return Err("AUR RPC returned incomplete probe data".into());
    }

    Ok(format!("AUR RPC available via {transport}"))
}

// ==========================================
// READ-ONLY UPDATE DISCOVERY
// ==========================================

fn parse_updates(output: &Output) -> ResolveResult<UpdateList> {
    if !matches!(output.code, 0 | 1) {
        return Err(format!(
            "AUR update check failed: {}",
            diagnostic(&combined_output(output)),
        ));
    }

    if output.code == 1 {
        if output.stdout.trim().is_empty() && output.stderr.trim().is_empty() {
            return Ok(UpdateList {
                names: Vec::new(),
                rows: Vec::new(),
            });
        }

        return Err(format!(
            "AUR update check failed: {}",
            diagnostic(&combined_output(output)),
        ));
    }

    if transient(&combined_output(output)) {
        return Err(diagnostic(&combined_output(output)));
    }

    let mut names = Vec::new();
    let mut rows = Vec::new();

    for line in output.stdout.lines() {
        let line = line.trim();

        if line.is_empty() {
            continue;
        }

        let fields: Vec<&str> = line.split_whitespace().collect();

        if fields.len() < 4 || fields[2] != "->" || !valid_package(fields[0]) {
            return Err(format!("Unrecognized AUR update record: {line}"));
        }

        let name = fields[0].to_owned();

        if !names.contains(&name) {
            names.push(name);
            rows.push(line.to_owned());
        }
    }

    if names.len() > MAX_TARGETS {
        return Err(format!("Too many AUR targets: {}", names.len()));
    }

    Ok(UpdateList { names, rows })
}

fn update_list(helper: &str) -> ResolveResult<UpdateList> {
    let mut error = String::new();

    for attempt in 0..3 {
        let result = capture(helper, &["-Qua", "--color", "never"], 45).and_then(|output| {
            if output.code == 124 {
                Err("AUR query timed out".into())
            } else {
                parse_updates(&output)
            }
        });

        match result {
            Ok(list) => return Ok(list),

            Err(e) => {
                let retry = transient(&e);

                error = e;

                if !retry || attempt == 2 {
                    break;
                }

                crate::shutdown::scan_delay(Duration::from_secs(if attempt == 0 { 2 } else { 5 }));
            }
        }
    }

    Err(error)
}

pub(super) fn scan_source(helper: &str) -> Source {
    let mut source = Source {
        name: "AUR".into(),
        automatic: false,
        ..Default::default()
    };

    match probe().and_then(|_| update_list(helper)) {
        Ok(list) => {
            source.items = list.rows;
        }

        Err(error) => {
            source.error = error;
        }
    }

    source
}

// ==========================================
// PARU DEPENDENCY PLAN
// ==========================================

fn parse_plan(output: &Output, targets: &[String]) -> ResolveResult<Plan> {
    let full = combined_output(output);

    if output.code == 124 || transient(&full) {
        return Err(format!(
            "Dependency query network failure: {}",
            diagnostic(&full),
        ));
    }

    let mut plan = Plan::default();

    for line in output.stdout.lines() {
        let line = line.trim();

        if line.is_empty() {
            continue;
        }

        let fields: Vec<&str> = line.split_whitespace().collect();

        match fields.first().copied() {
            Some("CONFLICT") | Some("MISSING") => {
                plan.issues.push(line.into());
            }

            Some("AUR") => {
                if fields.len() != 4 || !valid_package(fields[3]) {
                    return Err(format!("Invalid AUR plan line: {line}"));
                }

                plan.aur.insert(fields[3].into());
            }

            Some("REPO") | Some("INSTALL") => {
                if fields.len() != 4 || !valid_package(fields[2]) || !valid_package(fields[3]) {
                    return Err(format!("Invalid repository plan: {line}"));
                }

                plan.repo.insert(format!("{}/{}", fields[2], fields[3],));
            }

            _ => {
                return Err(format!("Unknown dependency plan record: {line}"));
            }
        }

        plan.raw.push(line.into());
    }

    if !plan.issues.is_empty() {
        return Ok(plan);
    }

    if output.code != 0 {
        return Err(format!(
            "Dependency planner exited {}: {}",
            output.code,
            diagnostic(&full),
        ));
    }

    // Exit status alone is not sufficient.
    // Every requested target must be represented.

    for target in targets {
        if !plan.aur.contains(target) {
            return Err(format!("Target missing from AUR plan: {target}"));
        }
    }

    Ok(plan)
}

fn plan_once(targets: &[String], budget: &mut Budget) -> ResolveResult<Plan> {
    let mut args = vec![
        "-P",
        "--order",
        "--aur",
        "--color",
        "never",
        "--nouseask",
        "--",
    ];

    args.extend(targets.iter().map(String::as_str));

    let timeout = budget.next_timeout()?;

    let output = capture("/usr/bin/paru", &args, timeout)?;

    parse_plan(&output, targets)
}

fn get_plan(targets: &[String], budget: &mut Budget) -> ResolveResult<Plan> {
    let mut error = String::new();

    for attempt in 0..3 {
        match plan_once(targets, budget) {
            Ok(plan) => return Ok(plan),

            Err(e) => {
                let retry = transient(&e);

                error = e;

                if !retry || attempt == 2 {
                    break;
                }

                crate::shutdown::scan_delay(Duration::from_secs(if attempt == 0 { 2 } else { 5 }));
            }
        }
    }

    Err(error)
}

// ==========================================
// INSTALLED PROVIDER PROTECTION
// ==========================================

fn add_unresolved(report: &mut Report, targets: &[String], reason: &str) {
    for name in targets {
        report.unresolved.insert(name.clone(), reason.to_owned());
    }
}

// ==========================================
// CONFLICT ISOLATION
// ==========================================

fn isolate(
    targets: &[String],
    report: &mut Report,
    budget: &mut Budget,
    observed_aur: &mut BTreeSet<String>,
) {
    if targets.is_empty() {
        return;
    }

    match get_plan(targets, budget) {
        Ok(plan) => {
            observed_aur.extend(plan.aur.iter().cloned());

            if plan.issues.is_empty() {
                report.accepted.extend(targets.iter().cloned());

                return;
            }

            if targets.len() == 1 {
                report
                    .blocked
                    .insert(targets[0].clone(), plan.issues.join("\n"));

                return;
            }

            let middle = targets.len() / 2;

            isolate(&targets[..middle], report, budget, observed_aur);

            isolate(&targets[middle..], report, budget, observed_aur);
        }

        Err(error) => {
            // Network errors are not dependency conflicts.
            // Avoid multiplying a failing RPC request
            // into hundreds of smaller requests.

            add_unresolved(report, targets, &error);
        }
    }
}

// ==========================================
// CROSS-GROUP CONFLICTS
// ==========================================

fn merge_group(
    group: &[String],
    accepted: &mut Vec<String>,
    report: &mut Report,
    budget: &mut Budget,
) {
    if group.is_empty() {
        return;
    }

    let mut combined = accepted.clone();

    combined.extend(group.iter().cloned());

    match get_plan(&combined, budget) {
        Ok(plan) if plan.issues.is_empty() => {
            *accepted = combined;
        }

        Ok(plan) if group.len() == 1 => {
            report.blocked.insert(
                group[0].clone(),
                format!("Conflict with combined plan:\n{}", plan.issues.join("\n")),
            );
        }

        Ok(_) => {
            let middle = group.len() / 2;

            merge_group(&group[..middle], accepted, report, budget);

            merge_group(&group[middle..], accepted, report, budget);
        }

        Err(error) => {
            add_unresolved(report, group, &error);
        }
    }
}

// ==========================================
// PACKAGE METADATA
// ==========================================

fn summarize(report: &Report) -> String {
    let mut out = format!("AUR transaction report (Engine V2)\nRequested: {}\nCompatible plan: {}\nConfirmed updated: {}\nBlocked: {}\nUnresolved: {}\nStill pending: {}\nDependency requests: {}\nNative projections: {}\nInstallation started: {}\nInstaller succeeded: {}\nVerification succeeded: {}\n",
        report.requested.len(),report.accepted.len(),report.installed_confirmed.len(),report.blocked.len(),report.unresolved.len(),report.pending_after.len(),report.plan_requests,report.projection_requests,report.installation_started,report.installation_succeeded,report.verification_succeeded);
    for n in &report.network {
        out.push_str(&format!("\n{n}"));
    }
    let issues = if report.verification_succeeded {
        &report.database_post
    } else {
        &report.database_baseline
    };
    if !issues.is_empty() {
        out.push_str("\n\nExisting database warning:");
        for issue in issues {
            out.push_str(&format!("\n{}", issue.join(": ")));
        }
    }
    for (n, e) in &report.blocked {
        out.push_str(&format!("\n\nBLOCKED: {n}\n{e}"));
    }
    for (n, e) in &report.unresolved {
        out.push_str(&format!("\n\nUNRESOLVED: {n}\n{e}"));
    }
    if !report.pending_after.is_empty() {
        out.push_str(&format!(
            "\n\nStill pending:\n{}",
            report.pending_after.join("\n")
        ));
    }
    if !report.error.is_empty() {
        out.push_str(&format!("\n\nError:\n{}", report.error));
    }
    out.push_str("\n\nFull report and dependency graph: aur-plan.json");
    out
}

fn persist(state: &mut State, report: &Report) -> ResolveResult<()> {
    state.aur_report = summarize(report);

    write("aur-plan.json", report).map_err(|e| format!("Cannot save dependency report: {e}"))?;

    write("state.json", state).map_err(|e| format!("Cannot save transaction state: {e}"))?;

    Ok(())
}

fn stage(state: &mut State, message: &str) -> ResolveResult<()> {
    state.status = message.into();

    append_log(&format!("[RESOLVER] {message}"));

    write("state.json", state).map_err(|e| format!("Cannot save resolver status: {e}"))
}

// ==========================================
// COMPLETE PLANNING PIPELINE
// ==========================================

fn prepare_inner(
    state: &mut State,
    helper: &str,
    report: &mut Report,
    budget: &mut Budget,
) -> ResolveResult<()> {
    if helper != "paru" {
        return Err("Conflict-aware installation requires Paru. Select Paru in Sources.".into());
    }
    stage(state, "AUR — checking service availability")?;
    report.network.push(probe()?);
    let names = vec!["paru".to_owned()];
    if rpc_request(&names, false, true).is_ok() {
        report.network.push("IPv6 RPC probe succeeded".into());
    } else {
        report.network.push("IPv6 unavailable; Aurora RPC requests use IPv4 / HTTP 1.1 fallback when necessary. Paru transport is independent.".into());
    }
    stage(state, "AUR — taking native dependency baseline")?;
    let snapshot = native_call("snapshot", "aur-baseline-v2.json", false)?;
    report.database_baseline =
        serde_json::from_value(snapshot["issues"].clone()).map_err(|e| e.to_string())?;
    if !report.database_baseline.is_empty() {
        append_log("[WARNING] Pre-existing package dependency issues detected; projected impact will be checked");
    }
    persist(state, report)?;
    stage(state, "AUR — obtaining pending updates")?;
    let updates = update_list(helper)?;
    for row in &updates.rows {
        let parts: Vec<&str> = row.split_whitespace().collect();
        if parts.len() != 4 || parts[2] != "->" {
            return Err(format!("Unrecognized version record: {row}"));
        }
        report
            .expected_versions
            .insert(parts[0].into(), parts[3].into());
    }
    report.requested = updates.names;
    if report.requested.is_empty() {
        return Ok(());
    }
    stage(state, "AUR — resolving dependencies and conflicts")?;
    let requested = report.requested.clone();
    let mut observed = BTreeSet::new();
    isolate(&requested, report, budget, &mut observed);
    report.accepted.sort();
    report.accepted.dedup();
    if report.accepted.is_empty() {
        return Ok(());
    }
    stage(state, "AUR — validating combined package plan")?;
    let combined = get_plan(&report.accepted, budget)?;
    if !combined.issues.is_empty() {
        let candidates = std::mem::take(&mut report.accepted);
        let mut accepted = Vec::new();
        merge_group(&candidates, &mut accepted, report, budget);
        report.accepted = accepted;
    }
    if report.accepted.is_empty() {
        return Ok(());
    }
    let candidates = report.accepted.clone();
    let plan = get_plan(&candidates, budget)?;
    if !plan.issues.is_empty() {
        return Err(format!(
            "Combined plan contains conflicts: {}",
            plan.issues.join("\n")
        ));
    }
    stage(
        state,
        "AUR — projecting dependency graph against installed system",
    )?;
    let graph = project(report, &candidates, &plan)?;
    report.graph = graph.clone();
    if graph["approved"].as_bool() != Some(true) {
        append_log(&format!("[PROJECTION] {}", projected_errors(&graph)));
        let mut accepted = Vec::new();
        // Split a rejected group rather than repeating the exact same plan.
        if candidates.len() == 1 {
            report
                .blocked
                .insert(candidates[0].clone(), projected_errors(&graph));
        } else {
            let mid = candidates.len() / 2;
            admit_group(&candidates[..mid], &mut accepted, report, budget);
            admit_group(&candidates[mid..], &mut accepted, report, budget);
        }
        report.accepted = accepted;
    }
    if report.accepted.is_empty() {
        return Ok(());
    }
    stage(state, "AUR — final pre-install validation")?;
    let targets = report.accepted.clone();
    let final_plan = get_plan(&targets, budget)?;
    if !final_plan.issues.is_empty() {
        return Err(format!(
            "Final plan has conflicts: {}",
            final_plan.issues.join("\n")
        ));
    }
    report.graph = project(report, &targets, &final_plan)?;
    if report.graph["approved"].as_bool() != Some(true) {
        return Err(format!(
            "Final projection rejected: {}",
            projected_errors(&report.graph)
        ));
    }
    report.final_plan = final_plan.raw;
    persist(state, report)?;
    Ok(())
}

pub(super) fn prepare(state: &mut State, helper: &str) -> ResolveResult<Report> {
    let mut report = Report {
        timestamp: Local::now().to_rfc3339(),

        ..Default::default()
    };

    let mut budget = Budget::new();

    let result = prepare_inner(state, helper, &mut report, &mut budget);

    report.plan_requests = budget.calls;

    if let Err(error) = result {
        report.error = error.clone();

        // No validated plan is allowed to reach
        // the installer after a planning failure.

        let candidates = std::mem::take(&mut report.accepted);

        add_unresolved(&mut report, &candidates, &error);

        persist(state, &report)?;

        return Err(error);
    }

    // Installation start is recorded immediately before dispatch.

    persist(state, &report)?;

    append_log(&format!(
        "[RESOLVER] requested={} accepted={} \
         blocked={} unresolved={}",
        report.requested.len(),
        report.accepted.len(),
        report.blocked.len(),
        report.unresolved.len(),
    ));

    for (name, reason) in &report.blocked {
        append_log(&format!("[BLOCKED] {name}: {reason}"));
    }

    Ok(report)
}

// ==========================================
// POST-INSTALL VERIFICATION
// ==========================================

fn installation_failure(report: &Report) -> String {
    if report.verification_succeeded && !report.installed_confirmed.is_empty() {
        format!("AUR partial: {} confirmed updated; {} blocked; {} unresolved; {} still pending. Installer reported an error; see full AUR report. {}",
            report.installed_confirmed.len(), report.blocked.len(), report.unresolved.len(), report.pending_after.len(), report.error)
    } else {
        format!("AUR installation failed: {}", report.error)
    }
}

fn target_versions(report: &Report, targets: &[String]) -> Vec<(String, String)> {
    let mut versions: Vec<_> = targets
        .iter()
        .filter_map(|name| {
            report
                .expected_versions
                .get(name)
                .map(|version| (name.clone(), version.clone()))
        })
        .collect();
    versions.sort();
    versions.dedup();
    versions
}

pub(super) fn retry_guard(state: &mut State, report: &mut Report) -> ResolveResult<()> {
    let current = target_versions(report, &report.accepted);
    if let Some(memo) = state.aur_failure.as_ref() {
        if crate::activity::same_plan(memo, &current, report.accepted.len()) {
            if !crate::activity::take_retry(memo.attempt) {
                let error=format!("AUR retry paused: same pending target versions as the previous verified failed build ({}). Review Activity and allow one retry after correcting the cause.",memo.category);
                report.error = error.clone();
                persist(state, report)?;
                return Err(error);
            }
            append_log("[RECOVERY] Explicit one-use retry permit accepted");
        } else {
            let _ = std::fs::remove_file(file("aur-retry-once.json"));
        }
    }
    Ok(())
}

pub(super) fn finish(
    state: &mut State,
    mut report: Report,
    installation: ResolveResult<()>,
) -> ResolveResult<()> {
    if report.requested.is_empty() {
        report.verification_succeeded = true;
        report.database_post = report.database_baseline.clone();
        persist(state, &report)?;
        return Ok(());
    }
    if report.accepted.is_empty() {
        report.error = format!(
            "No compatible AUR targets. Blocked: {}; unresolved: {}",
            report.blocked.len(),
            report.unresolved.len()
        );
        persist(state, &report)?;
        return Err(report.error);
    }
    report.installation_succeeded = installation.is_ok();
    if let Err(e) = installation {
        report.error = e;
    }
    stage(state, "AUR — verifying installed versions and dependencies")?;
    let check = native_input(&report, &report.accepted, &report.final_plan)
        .and_then(|_| native_call("verify", "aur-post-v2.json", true));
    match check {
        Ok(value) => {
            report.post_check = value.clone();
            let confirmed: Result<Vec<String>, _> =
                serde_json::from_value(value["confirmed"].clone());
            let pending: Result<Vec<String>, _> = serde_json::from_value(value["pending"].clone());
            let remaining: Result<Vec<Vec<String>>, _> =
                serde_json::from_value(value["remaining_issues"].clone());
            match (confirmed, pending, remaining) {
                (Ok(c), Ok(p), Ok(r)) => {
                    report.installed_confirmed = c;
                    report.pending_after = p;
                    report.database_post = r;
                    report.verification_succeeded = value["approved"].as_bool() == Some(true);
                }
                _ => report
                    .error
                    .push_str("\nInvalid native post-install response"),
            }
            if !report.verification_succeeded {
                report.error.push_str(&format!(
                    "\nPost-install dependency verification failed: {}",
                    value["new_issues"]
                ));
            }
        }
        Err(e) => report
            .error
            .push_str(&format!("\nPost-install verification failed: {e}")),
    }
    if report.verification_succeeded {
        if !report.installation_succeeded
            && report.installation_started
            && !report.pending_after.is_empty()
        {
            let targets = target_versions(&report, &report.pending_after);
            if targets.len() == report.pending_after.len() {
                state.aur_failure = Some(crate::activity::FailureMemo {
                    attempt: state.last_attempt,
                    targets,
                    category: crate::activity::summary("error", &report.error),
                });
            }
        } else if report.installation_succeeded {
            state.aur_failure = None;
        }
    }
    persist(state, &report)?;
    append_log(&summarize(&report));
    if !report.installation_succeeded {
        return Err(installation_failure(&report));
    }
    if !report.verification_succeeded {
        return Err(format!(
            "AUR installation could not be verified: {}",
            report.error
        ));
    }
    if !report.blocked.is_empty()
        || !report.unresolved.is_empty()
        || !report.pending_after.is_empty()
    {
        return Err(format!("AUR partial: {} confirmed updated; {} blocked; {} unresolved; {} still pending. See AUR transaction report.",report.installed_confirmed.len(),report.blocked.len(),report.unresolved.len(),report.pending_after.len()));
    }
    Ok(())
}

// ==========================================
// REGRESSION TESTS
// ==========================================

#[cfg(test)]
mod tests {
    use super::*;

    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            code,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn updates_parse_correctly() {
        let result = parse_updates(&output(
            0,
            "package-a 1-1 -> 2-1\n\
             package-b 2-1 -> 3-1\n",
            "",
        ))
        .unwrap();

        assert_eq!(result.names, vec!["package-a", "package-b"]);
    }

    #[test]
    fn empty_query_is_successful() {
        let result = parse_updates(&output(1, "", "")).unwrap();

        assert!(result.names.is_empty());
    }

    #[test]
    fn query_error_not_treated_as_empty() {
        assert!(
            parse_updates(&output(1, "", "connection closed before message completed",)).is_err()
        );
    }

    #[test]
    fn conflict_with_exit_zero_is_detected() {
        let plan = parse_plan(
            &output(
                0,
                "CONFLICT LOCAL jack2 pipewire-jack jack\n\
                 REPO MAKE extra jack2\n\
                 AUR TARGET lib32-mpg123 lib32-mpg123\n",
                "",
            ),
            &["lib32-mpg123".into()],
        )
        .unwrap();

        assert_eq!(plan.issues.len(), 1);
    }

    #[test]
    fn missing_dependency_is_detected() {
        let plan = parse_plan(
            &output(1, "MISSING dependency-a package-a\n", ""),
            &["package-a".into()],
        )
        .unwrap();

        assert!(!plan.issues.is_empty());
    }

    #[test]
    fn safe_plan_recognized() {
        let plan = parse_plan(
            &output(
                0,
                "REPO MAKE extra cmake\n\
                 AUR DEP dependency dependency\n\
                 AUR TARGET package-a package-a\n",
                "",
            ),
            &["package-a".into()],
        )
        .unwrap();

        assert!(plan.issues.is_empty());

        assert!(plan.repo.contains("extra/cmake"));
    }

    #[test]
    fn missing_target_fails_closed() {
        let result = parse_plan(
            &output(0, "AUR TARGET package-b package-b\n", ""),
            &["package-a".into()],
        );

        assert!(result.is_err());
    }

    #[test]
    fn network_error_not_classified_as_conflict() {
        let result = parse_plan(
            &output(1, "", "error sending request: connection closed"),
            &["package-a".into()],
        );

        assert!(result.is_err());
    }

    #[test]
    fn unknown_plan_format_is_rejected() {
        let result = parse_plan(&output(0, "unexpected output\n", ""), &["package-a".into()]);

        assert!(result.is_err());
    }

    #[test]
    fn request_budget_is_bounded() {
        let mut budget = Budget::new();

        for _ in 0..MAX_PLAN_REQUESTS {
            assert!(budget.next_timeout().is_ok());
        }

        assert!(budget.next_timeout().is_err());
    }
}

// AURORA_ENGINE_V2_DYNAMIC
// AUR-only safety: fresh checkupdates database on retry, no sync of the live DB.
pub(super) fn require_current_system() -> ResolveResult<()> {
    let mut last = String::new();
    let mut current = false;
    for attempt in 0..2 {
        let output = if attempt == 0 {
            capture("/usr/bin/checkupdates", &[], 120)
        } else {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos();
            let dir = file(&format!("checkupdates-v2-{}-{nonce}", std::process::id()));
            fs::create_dir(&dir).map_err(|e| e.to_string())?;
            let env_arg = format!("CHECKUPDATES_DB={}", dir.display());
            let output = capture("/usr/bin/env", &[&env_arg, "/usr/bin/checkupdates"], 120);
            let _ = fs::remove_dir_all(&dir);
            output
        };
        match output {
            Ok(value) if value.code == 0 && !value.stdout.trim().is_empty() => {
                return Err("Official repository updates are pending. Enable Pacman together with AUR and perform a full system update first.".into());
            }
            Ok(value)
                if value.code == 2
                    && value.stdout.trim().is_empty()
                    && !value.stderr.to_ascii_lowercase().contains("error")
                    && !value.stderr.to_ascii_lowercase().contains("failed") =>
            {
                if !value.stderr.trim().is_empty() {
                    append_log(&format!(
                        "[WARNING] checkupdates: {}",
                        diagnostic(&value.stderr)
                    ));
                }
                current = true;
                break;
            }
            Ok(value) => {
                last = format!(
                    "checkupdates exit {}: {}",
                    value.code,
                    diagnostic(&combined_output(&value))
                );
            }
            Err(e) => {
                last = e;
            }
        }
        if attempt == 0 {
            crate::shutdown::scan_delay(Duration::from_secs(2));
        }
    }
    if !current {
        return Err(format!(
            "Cannot verify official repository currency: {last}. No AUR installation started."
        ));
    }
    let local = capture("/usr/bin/pacman", &["-Qu"], 30)?;
    if !local.stdout.trim().is_empty() {
        return Err(
            "Local sync database shows pending official updates. Run a full system update first."
                .into(),
        );
    }
    if !matches!(local.code, 0 | 1) || !local.stderr.trim().is_empty() {
        return Err(format!(
            "Cannot verify local official updates: {}",
            diagnostic(&combined_output(&local))
        ));
    }
    Ok(())
}

// Separate, read-only libalpm metadata worker; no resident Python process.
const NATIVE_TIMEOUT: u64 = 150;
const MAX_PROJECTIONS: usize = 8;

fn native_path(name: &str) -> ResolveResult<String> {
    file(name)
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "Non-UTF8 state path unsupported by native worker".into())
}

fn native_call(action: &str, output: &str, plan: bool) -> ResolveResult<Value> {
    let destination = file(output);
    if let Err(e) = fs::remove_file(&destination) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(e.to_string());
        }
    }
    let mut args = vec![
        native_path("engine-v2.py")?,
        action.to_owned(),
        "--output".into(),
        native_path(output)?,
    ];
    if action != "snapshot" {
        args.extend(["--baseline".into(), native_path("aur-baseline-v2.json")?]);
    }
    if plan {
        args.extend([
            "--plan".into(),
            native_path("aur-projection-input-v2.json")?,
        ]);
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = capture("/usr/bin/python3", &refs, NATIVE_TIMEOUT)?;
    if result.code != 0 {
        return Err(format!(
            "Native dependency engine ({action}): exit {}: {}",
            result.code,
            diagnostic(&combined_output(&result))
        ));
    }
    let data = fs::read(destination).map_err(|e| e.to_string())?;
    serde_json::from_slice(&data).map_err(|e| format!("Invalid engine response: {e}"))
}

fn native_input(report: &Report, targets: &[String], plan: &[String]) -> ResolveResult<()> {
    write(
        "aur-projection-input-v2.json",
        &json!({
            "accepted": targets, "final_plan": plan, "expected_versions": report.expected_versions,
        }),
    )
    .map_err(|e| format!("Cannot save projection input: {e}"))
}

fn projected_errors(graph: &Value) -> String {
    graph["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(20)
        .collect::<Vec<_>>()
        .join("\n")
}

fn project(report: &mut Report, targets: &[String], plan: &Plan) -> ResolveResult<Value> {
    if report.projection_requests >= MAX_PROJECTIONS {
        return Err("Native projection limit reached".into());
    }
    report.projection_requests += 1;
    let excluded: Vec<&str> = plan
        .aur
        .iter()
        .filter(|n| report.blocked.contains_key(*n) || report.unresolved.contains_key(*n))
        .map(String::as_str)
        .collect();
    if !excluded.is_empty() {
        return Ok(
            json!({"approved":false,"errors":[format!("Plan depends on excluded targets: {}",excluded.join(", "))]}),
        );
    }
    native_input(report, targets, &plan.raw)?;
    let graph = native_call("simulate", "aur-simulation-v2.json", true)?;
    if graph["approved"].as_bool().is_none() {
        return Err("Native projection returned no decision".into());
    }
    Ok(graph)
}

// Greedy bounded re-planning: a group is admitted only after the combined
// Paru plan AND dependency projection pass. Network/unknown failures are not
// treated as proof of conflict. The final complete group is checked again.
fn admit_group(
    group: &[String],
    accepted: &mut Vec<String>,
    report: &mut Report,
    budget: &mut Budget,
) {
    if group.is_empty() {
        return;
    }
    // Reserve one projection for final pre-install validation.
    if report.projection_requests + 1 >= MAX_PROJECTIONS {
        add_unresolved(report, group, "Native re-planning budget exhausted");
        return;
    }
    let mut combined = accepted.clone();
    combined.extend(group.iter().cloned());
    combined.sort();
    combined.dedup();
    let outcome = get_plan(&combined, budget).and_then(|plan| {
        if !plan.issues.is_empty() {
            return Ok((false, plan.issues.join("\n")));
        }
        let graph = project(report, &combined, &plan)?;
        Ok((
            graph["approved"].as_bool() == Some(true),
            projected_errors(&graph),
        ))
    });
    match outcome {
        Ok((true, _)) => *accepted = combined,
        Ok((false, reason)) if group.len() == 1 => {
            report.blocked.insert(group[0].clone(), reason);
        }
        Ok((false, _)) => {
            let mid = group.len() / 2;
            admit_group(&group[..mid], accepted, report, budget);
            admit_group(&group[mid..], accepted, report, budget);
        }
        Err(e) => add_unresolved(report, group, &e),
    }
}

pub(super) fn mark_installation_started(
    state: &mut State,
    report: &mut Report,
) -> ResolveResult<()> {
    report.installation_started = true;
    persist(state, report)
}

#[cfg(test)]
mod lifetime_partial_tests {
    use super::*;
    #[test]
    fn lifetime_partial_verified_updates() {
        let r = Report {
            verification_succeeded: true,
            installed_confirmed: vec!["a".into(); 18],
            pending_after: vec!["b".into(); 3],
            error: "exit status: 1".into(),
            ..Report::default()
        };
        assert!(installation_failure(&r).starts_with("AUR partial: 18 confirmed updated"));
    }
    #[test]
    fn lifetime_no_partial_without_verification_or_progress() {
        let mut r = Report {
            installed_confirmed: vec!["a".into()],
            ..Report::default()
        };
        assert!(installation_failure(&r).starts_with("AUR installation failed:"));
        r.verification_succeeded = true;
        r.installed_confirmed.clear();
        assert!(installation_failure(&r).starts_with("AUR installation failed:"));
    }
}
