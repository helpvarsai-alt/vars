//! Run a command under the guard: snapshot first, checkpoint during, and stop
//! the whole process group when the spend or time cap passes.

use std::ffi::OsString;
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::manifest::Manifest;
use crate::state::State;
use crate::util;
use crate::{err, Error, Result};

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn signal(sig: i32, handler: usize) -> usize;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

const SIGINT: i32 = 2;
const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn mark_interrupt(_sig: i32) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        signal(SIGINT, mark_interrupt as *const () as usize);
        signal(SIGTERM, mark_interrupt as *const () as usize);
    }
}

pub fn pid_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    if let Some(state) = proc_state(pid) {
        // A zombie has exited; it must not keep the guard waiting.
        return state != 'Z' && state != 'X';
    }
    unsafe { kill(pid, 0) == 0 }
}

pub fn group_alive(pgid: i32) -> bool {
    if pgid <= 1 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else {
                    continue;
                };
                if group_member(pid, pgid) {
                    return true;
                }
            }
            return false;
        }
    }
    unsafe { kill(-pgid, 0) == 0 }
}

#[cfg(target_os = "linux")]
fn group_member(pid: i32, pgid: i32) -> bool {
    let Ok(text) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(after) = text.rfind(')') else {
        return false;
    };
    let mut fields = text[after + 1..].split_whitespace();
    let state = fields.next().unwrap_or("Z");
    let _ppid = fields.next();
    let pgrp: i32 = fields.next().and_then(|v| v.parse().ok()).unwrap_or(-1);
    pgrp == pgid && state != "Z" && state != "X"
}

#[cfg(target_os = "linux")]
fn proc_state(pid: i32) -> Option<char> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = text.rfind(')')?;
    text[after + 1..].split_whitespace().next()?.chars().next()
}

#[cfg(not(target_os = "linux"))]
fn proc_state(_pid: i32) -> Option<char> {
    None
}

fn send(pid: i32, sig: i32) {
    if pid > 0 {
        unsafe {
            kill(pid, sig);
        }
    }
}

/// Reap a direct child if it has exited. No-op when the pid is not our child.
/// Used to clear zombies on macOS after a kill.
fn reap_child(pid: i32) {
    if pid <= 0 {
        return;
    }
    unsafe {
        let mut status: i32 = 0;
        // WNOHANG == 1 on both Linux and macOS.
        let _ = waitpid(pid, &mut status, 1);
    }
}

fn send_group(pgid: i32, sig: i32) {
    if pgid > 1 {
        unsafe {
            kill(-pgid, sig);
        }
    }
}

/// Stop a process tree: graceful signal first, then SIGKILL.
fn terminate_tree(pid: i32, pgid: i32) -> bool {
    send_group(pgid, SIGTERM);
    send(pid, SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !pid_alive(pid) && !group_alive(pgid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    send_group(pgid, SIGKILL);
    send(pid, SIGKILL);
    // On platforms without /proc (macOS) a freshly killed process can linger
    // as a zombie until its parent reaps it. Reap the direct child we own and
    // give the OS a moment to tear down the rest of the group before deciding.
    reap_child(pid);
    for _ in 0..20 {
        if !pid_alive(pid) && !group_alive(pgid) {
            return true;
        }
        reap_child(pid);
        std::thread::sleep(Duration::from_millis(50));
    }
    !pid_alive(pid) && !group_alive(pgid)
}

#[derive(Clone, Debug)]
pub struct WatchSpec {
    pub cap_dollars: Option<f64>,
    pub cap_secs: Option<u64>,
    pub cost_log: Option<PathBuf>,
    pub checkpoint_secs: Option<u64>,
    pub command: Vec<OsString>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CapHit {
    Spend(f64),
    Time(u64),
}

/// Pure cap logic, easy to test. Spend beats time when both trip.
pub fn cap_check(
    spend: Option<f64>,
    cap_dollars: Option<f64>,
    elapsed_secs: u64,
    cap_secs: Option<u64>,
) -> Option<CapHit> {
    if let (Some(spend), Some(cap)) = (spend, cap_dollars) {
        if spend >= cap {
            return Some(CapHit::Spend(spend));
        }
    }
    if let Some(cap) = cap_secs {
        if elapsed_secs >= cap {
            return Some(CapHit::Time(elapsed_secs));
        }
    }
    None
}

/// Read the last dollar amount from a cost file. Missing file means unknown.
pub fn read_spend(path: &Path) -> Option<f64> {
    let bytes = fs::read(path).ok()?;
    let slice = if bytes.len() > 1024 * 1024 {
        &bytes[bytes.len() - 1024 * 1024..]
    } else {
        &bytes[..]
    };
    parse_spend_text(&String::from_utf8_lossy(slice))
}

/// A cost file holds a running dollar total. Only a bare number, or a number
/// on a line that names `cost`, `spend`, `total`, `usd` or `$`, is used. This
/// keeps timestamps and clock values out of the spend number.
pub fn parse_spend_text(text: &str) -> Option<f64> {
    let mut last = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(v) = line.parse::<f64>() {
            if v.is_finite() {
                last = Some(v);
            }
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let marked = lower.starts_with('$')
            || lower.contains("cost")
            || lower.contains("spend")
            || lower.contains("total")
            || lower.contains("usd");
        if !marked {
            continue;
        }
        for token in line.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
            if token.is_empty() || token == "." {
                continue;
            }
            if let Ok(v) = token.parse::<f64>() {
                if v.is_finite() {
                    last = Some(v);
                }
            }
        }
    }
    last
}

/// Removes the run record when the guard is dropped, including on errors.
struct RunRecordFile {
    path: PathBuf,
}

impl Drop for RunRecordFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A command started by `vars watch` and recorded under `.vars/runs`.
#[derive(Clone, Debug)]
pub struct RunRecord {
    pub id: String,
    pub pid: i32,
    pub pgid: i32,
    pub started: u64,
    pub start_ticks: Option<u64>,
    pub snapshot: String,
    pub command: String,
}

impl RunRecord {
    pub fn render(&self) -> String {
        let mut out = String::from("vars-run 1\n");
        out.push_str(&format!("id\t{}\n", self.id));
        out.push_str(&format!("pid\t{}\n", self.pid));
        out.push_str(&format!("pgid\t{}\n", self.pgid));
        out.push_str(&format!("started\t{}\n", self.started));
        out.push_str(&format!(
            "start_ticks\t{}\n",
            self.start_ticks.map(|v| v.to_string()).unwrap_or_default()
        ));
        out.push_str(&format!("snapshot\t{}\n", self.snapshot));
        out.push_str(&format!(
            "command\t{}\n",
            util::escape(self.command.as_bytes())
        ));
        out
    }

    pub fn parse(text: &str) -> Option<RunRecord> {
        if !text.starts_with("vars-run 1") {
            return None;
        }
        let mut rec = RunRecord {
            id: String::new(),
            pid: 0,
            pgid: 0,
            started: 0,
            start_ticks: None,
            snapshot: String::new(),
            command: String::new(),
        };
        for line in text.lines().skip(1) {
            let Some((k, v)) = line.split_once('\t') else {
                continue;
            };
            match k {
                "id" => rec.id = v.to_string(),
                "pid" => rec.pid = v.parse().unwrap_or(0),
                "pgid" => rec.pgid = v.parse().unwrap_or(0),
                "started" => rec.started = v.parse().unwrap_or(0),
                "start_ticks" => rec.start_ticks = v.parse().ok(),
                "snapshot" => rec.snapshot = v.to_string(),
                "command" => rec.command = String::from_utf8_lossy(&util::unescape(v)).to_string(),
                _ => {}
            }
        }
        if rec.id.is_empty() || rec.pid <= 0 {
            return None;
        }
        Some(rec)
    }
}

pub fn list_runs(state: &State) -> Vec<RunRecord> {
    let mut out = Vec::new();
    let read = match fs::read_dir(state.runs_dir()) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for entry in read.flatten() {
        if let Ok(text) = fs::read_to_string(entry.path()) {
            if let Some(rec) = RunRecord::parse(&text) {
                out.push(rec);
            }
        }
    }
    out.sort_by_key(|r| r.started);
    out
}

/// A run is alive when its pid exists and, on Linux, the process start time
/// still matches. This guards against pid reuse.
pub fn run_alive(rec: &RunRecord) -> bool {
    if !pid_alive(rec.pid) {
        return false;
    }
    match (proc_start_ticks(rec.pid), rec.start_ticks) {
        (Some(now), Some(then)) => now == then,
        _ => true,
    }
}

#[cfg(target_os = "linux")]
fn proc_start_ticks(pid: i32) -> Option<u64> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = text.rfind(')')?;
    text[after_comm + 1..]
        .split_whitespace()
        .nth(19)
        .and_then(|v| v.parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn proc_start_ticks(_pid: i32) -> Option<u64> {
    None
}

fn unique_run_id(state: &State) -> String {
    let base = format!(
        "run-{}-{}",
        util::stamp(util::now_unix()),
        std::process::id()
    );
    let mut candidate = base.clone();
    let mut n = 2;
    while state.runs_dir().join(format!("{candidate}.run")).exists() {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

fn skipped_counts(m: &Manifest) -> (u64, u64) {
    let secrets = m.skipped.iter().filter(|s| s.reason == "secret").count() as u64;
    let ignored = m
        .skipped
        .iter()
        .filter(|s| s.reason.contains("ignored"))
        .count() as u64;
    (secrets, ignored)
}

fn print_skips(m: &Manifest) {
    let (secrets, ignored) = skipped_counts(m);
    if secrets > 0 || ignored > 0 {
        println!(
            "vars: skipped {secrets} secret file(s), {ignored} ignored build path(s); run `vars snapshots` for details"
        );
    }
}

pub fn run(state: &State, spec: &WatchSpec) -> Result<i32> {
    if spec.command.is_empty() {
        return err("no command given. Use: vars watch [--cap 2.00] -- <command>");
    }
    state.ensure_dirs()?;
    install_signal_handlers();

    let started = Instant::now();
    println!("vars watch: root {}", state.root.display());
    let start_sig = crate::snapshot::tree_signature(state)?.0;
    let start = crate::snapshot::create(state, "watch-start")?;
    println!(
        "vars watch: snapshot {} ({} files, {})",
        start.id,
        start.files,
        util::human_bytes(start.bytes)
    );
    print_skips(&start);

    let run_id = unique_run_id(state);
    let explicit_cost = spec
        .cost_log
        .clone()
        .or_else(|| std::env::var_os("VARS_COST_LOG").map(PathBuf::from));
    let spend_file = explicit_cost
        .clone()
        .unwrap_or_else(|| state.tmp_dir().join(format!("{run_id}.spend")));
    // Never delete a cost file the user pointed us at.
    if explicit_cost.is_none() {
        let _ = fs::remove_file(&spend_file);
    }

    let program = &spec.command[0];
    let mut cmd = Command::new(program);
    cmd.args(&spec.command[1..]);
    cmd.process_group(0);
    cmd.env("VARS_RUN_ID", &run_id);
    cmd.env("VARS_STATE_DIR", &state.dir);
    cmd.env("VARS_SPEND_FILE", &spend_file);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return err(format!("cannot start {}: {e}", program.to_string_lossy())),
    };

    let pid = child.id() as i32;
    let pgid = pid;
    // The time cap counts from the moment the agent starts, not from the
    // snapshot that protected the tree before it.
    let run_started = Instant::now();
    let record = RunRecord {
        id: run_id.clone(),
        pid,
        pgid,
        started: util::now_unix(),
        start_ticks: proc_start_ticks(pid),
        snapshot: start.id.clone(),
        command: spec
            .command
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(" "),
    };
    let record_path = state.runs_dir().join(format!("{run_id}.run"));
    fs::write(&record_path, record.render())?;
    let _record_guard = RunRecordFile {
        path: record_path.clone(),
    };

    if spec.cap_dollars.is_some() {
        if explicit_cost.is_none() {
            println!(
                "vars: spend cap reads {}; nothing updates it unless your wrapper writes dollars there",
                spend_file.display()
            );
        } else if !spend_file.exists() {
            println!(
                "vars: cost file {} does not exist; the spend cap cannot trip until it does",
                spend_file.display()
            );
        }
    }
    println!("vars watch: run {run_id} pid {pid} (Ctrl-C stops the tree)");

    let checkpoint_secs = spec
        .checkpoint_secs
        .unwrap_or(state.config.checkpoint_secs)
        .max(1);
    let mut last_checkpoint = run_started;
    let mut last_sig = start_sig.clone();
    let mut created = vec![start.id.clone()];
    let mut cap_hit: Option<CapHit> = None;
    let mut interrupted = false;
    let mut spend_seen: Option<f64> = None;
    let status: ExitStatus;

    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                status = st;
                break;
            }
            Ok(None) => {}
            Err(e) => {
                let _ = terminate_tree(pid, pgid);
                return Err(Error::Io(e));
            }
        }
        if INTERRUPTED.load(Ordering::SeqCst) {
            interrupted = true;
            let clean = terminate_tree(pid, pgid);
            println!(
                "vars: interrupt received; process tree {}",
                if clean { "stopped" } else { "may still run" }
            );
            status = match child.wait() {
                Ok(s) => s,
                Err(e) => return Err(Error::Io(e)),
            };
            break;
        }

        let elapsed = run_started.elapsed().as_secs();
        spend_seen = read_spend(&spend_file).or(spend_seen);
        if let Some(hit) = cap_check(spend_seen, spec.cap_dollars, elapsed, spec.cap_secs) {
            cap_hit = Some(hit);
            match hit {
                CapHit::Spend(s) => println!(
                    "vars: spend cap hit (${s:.2} of ${:.2}); stopping the process tree",
                    spec.cap_dollars.unwrap_or(0.0)
                ),
                CapHit::Time(s) => println!(
                    "vars: time cap hit ({s}s of {}s); stopping the process tree",
                    spec.cap_secs.unwrap_or(0)
                ),
            }
            let clean = terminate_tree(pid, pgid);
            println!(
                "vars: process tree {}",
                if clean { "stopped" } else { "may still run" }
            );
            status = match child.wait() {
                Ok(s) => s,
                Err(e) => return Err(Error::Io(e)),
            };
            break;
        }

        if last_checkpoint.elapsed().as_secs() >= checkpoint_secs {
            last_checkpoint = Instant::now();
            let current_sig = crate::snapshot::tree_signature(state)
                .ok()
                .map(|(sig, _, _)| sig);
            let changed = match &current_sig {
                Some(sig) => sig != &last_sig,
                None => true,
            };
            if changed {
                match crate::snapshot::create(state, "watch-step") {
                    Ok(snap) => {
                        println!("vars watch: checkpoint {} ({} files)", snap.id, snap.files);
                        created.push(snap.id.clone());
                        if let Some(sig) = current_sig {
                            last_sig = sig;
                        }
                    }
                    Err(e) => {
                        // Never leave the agent running without a guard.
                        let clean = terminate_tree(pid, pgid);
                        let _ = child.wait();
                        return Err(Error::Msg(format!(
                            "checkpoint snapshot failed, run stopped ({e}); process tree {}",
                            if clean { "stopped" } else { "may still run" }
                        )));
                    }
                }
            }
        }

        std::thread::sleep(Duration::from_millis(100));
    }

    let elapsed = started.elapsed();
    let end_sig = crate::snapshot::tree_signature(state)?.0;
    if end_sig != last_sig {
        match crate::snapshot::create(state, "watch-exit") {
            Ok(snap) => {
                println!(
                    "vars watch: final snapshot {} ({} files, {})",
                    snap.id,
                    snap.files,
                    util::human_bytes(snap.bytes)
                );
                created.push(snap.id.clone());
            }
            Err(e) => eprintln!("vars: final snapshot failed: {e}"),
        }
    }

    let pruned = crate::snapshot::prune(state, created.last().map(|s| s.as_str()))?;
    for id in &pruned {
        println!("vars: pruned old snapshot {id} (total cap)");
    }

    let code = status.code().unwrap_or(1);
    let state_word = if cap_hit.is_some() {
        "capped"
    } else if interrupted {
        "interrupted"
    } else {
        "finished"
    };
    println!(
        "vars watch: {state_word} with exit {code} in {:.1}s",
        elapsed.as_secs_f64()
    );
    if let Some(spend) = spend_seen {
        println!("vars watch: spend seen ${spend:.2}");
    }
    if created.len() > 1 || end_sig != start_sig {
        println!("vars watch: snapshots {}", created.join(", "));
        println!("vars watch: `vars undo` restores the latest snapshot");
    }

    if cap_hit.is_some() {
        return Ok(124);
    }
    if interrupted {
        return Ok(130);
    }
    Ok(code)
}

/// Stop every recorded run whose process tree is still alive.
pub fn stop_all(state: &State) -> Result<usize> {
    let mut stopped = 0;
    for rec in list_runs(state) {
        let path = state.runs_dir().join(format!("{}.run", rec.id));
        if run_alive(&rec) {
            println!(
                "vars: stopping {} (pid {}, {})",
                rec.id, rec.pid, rec.command
            );
            let clean = terminate_tree(rec.pid, rec.pgid);
            println!(
                "vars: {} {}",
                rec.id,
                if clean {
                    "stopped"
                } else {
                    "did not stop; check with ps"
                }
            );
            stopped += 1;
            if clean {
                let _ = fs::remove_file(&path);
            } else {
                println!("vars: kept {} so you can retry `vars stop`", rec.id);
            }
        } else {
            println!("vars: {} is not alive; removed stale record", rec.id);
            let _ = fs::remove_file(&path);
        }
    }
    Ok(stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn cap_time_and_spend() {
        assert_eq!(cap_check(None, None, 10, None), None);
        assert_eq!(cap_check(Some(0.5), Some(2.0), 999, None), None);
        assert_eq!(
            cap_check(Some(2.0), Some(2.0), 0, None),
            Some(CapHit::Spend(2.0))
        );
        assert_eq!(
            cap_check(Some(0.1), Some(2.0), 5, Some(5)),
            Some(CapHit::Time(5))
        );
        // Spend wins when both trip.
        assert_eq!(
            cap_check(Some(9.0), Some(2.0), 5, Some(5)),
            Some(CapHit::Spend(9.0))
        );
        // No spend source: the cap cannot trip on spend.
        assert_eq!(cap_check(None, Some(0.01), 0, None), None);
    }

    #[test]
    fn spend_file_parsing() {
        let dir = std::env::temp_dir().join(format!(
            "vars-spend-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cost.log");
        assert_eq!(read_spend(&path), None);
        let mut f = fs::File::create(&path).unwrap();
        writeln!(f, "0.10").unwrap();
        writeln!(f, "spend 0.85").unwrap();
        writeln!(f, "$1.40").unwrap();
        f.flush().unwrap();
        assert_eq!(read_spend(&path), Some(1.40));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn spend_parser_ignores_clocks_and_plain_prose() {
        assert_eq!(parse_spend_text(""), None);
        assert_eq!(parse_spend_text("elapsed 3600\n"), None);
        assert_eq!(parse_spend_text("2026-12-25 10:00:00\n"), None);
        assert_eq!(parse_spend_text("started\n"), None);
        assert_eq!(parse_spend_text("0.10\n"), Some(0.10));
        assert_eq!(parse_spend_text("$1.40\n"), Some(1.40));
        assert_eq!(parse_spend_text("spend 0.85\n"), Some(0.85));
        assert_eq!(parse_spend_text("total=2.50\n"), Some(2.50));
        // The last marked total wins, and a clock line in between is ignored.
        assert_eq!(
            parse_spend_text("cost 0.20\n2026-12-25 10:00:00\ncost 0.35\n"),
            Some(0.35)
        );
    }

    #[test]
    fn run_record_roundtrip() {
        let rec = RunRecord {
            id: "run-1".into(),
            pid: 42,
            pgid: 42,
            started: 100,
            start_ticks: Some(7),
            snapshot: "snap-1".into(),
            command: "agent --flag a b".into(),
        };
        let back = RunRecord::parse(&rec.render()).unwrap();
        assert_eq!(back.id, rec.id);
        assert_eq!(back.pid, 42);
        assert_eq!(back.start_ticks, Some(7));
        assert_eq!(back.command, rec.command);
    }
}
