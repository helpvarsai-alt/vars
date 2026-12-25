//! End-to-end tests through the real `vars` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_vars")
}

fn temp(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vars-it-{tag}-{}-{}",
        std::process::id(),
        vars::util::now_unix()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("vars runs")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// True only for a process that is still running. A zombie counts as stopped.
fn process_running(pid: i32) -> bool {
    if let Ok(text) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(after) = text.rfind(')') {
            if let Some(state) = text[after + 1..].split_whitespace().next() {
                return state != "Z" && state != "X";
            }
        }
    }
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn write_agent(dir: &Path) -> PathBuf {
    let path = dir.join("agent.sh");
    fs::write(
        &path,
        "#!/bin/sh\nsh -c 'while true; do echo bg >> bg-ticks.txt; sleep 0.1; done' &\nwhile true; do echo fg >> fg-ticks.txt; sleep 0.1; done\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn wait_for_ticks(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(dir.join("fg-ticks.txt").is_file() && dir.join("bg-ticks.txt").is_file()) {
        assert!(Instant::now() < deadline, "agent never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
}

fn assert_ticks_stopped(dir: &Path) {
    std::thread::sleep(Duration::from_millis(300));
    let fg = fs::read(dir.join("fg-ticks.txt")).unwrap().len();
    let bg = fs::read(dir.join("bg-ticks.txt")).unwrap().len();
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        fs::read(dir.join("fg-ticks.txt")).unwrap().len(),
        fg,
        "foreground loop still running"
    );
    assert_eq!(
        fs::read(dir.join("bg-ticks.txt")).unwrap().len(),
        bg,
        "background loop still running"
    );
}

fn snapshot_ids(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(dir.join(".vars/snapshots"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    ids.sort();
    ids
}

#[test]
fn init_creates_state_and_prints_hooks() {
    let dir = temp("init");
    let out = run(&dir, &["init"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(dir.join(".vars/config.v1").is_file());
    assert!(dir.join(".vars/snapshots").is_dir());
    let gitignore = fs::read_to_string(dir.join(".gitignore")).unwrap();
    assert!(gitignore.contains(".vars/"));
    let text = stdout(&out);
    assert!(text.contains("vars watch"));
    assert!(text.contains("vars undo"));
    assert!(text.contains("never copied"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn watch_then_undo_restores_deleted_tree_and_skips_secrets() {
    let dir = temp("undo");
    fs::create_dir_all(dir.join("src/deep")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
    fs::write(dir.join("src/deep/data.txt"), "keep me\n").unwrap();
    fs::write(dir.join("README.md"), "# demo\n").unwrap();
    fs::write(dir.join(".env"), "TOKEN=topsecretvalue123\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());

    let out = run(&dir, &["watch", "--", "true"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("skipped 1 secret file(s)"), "{text}");
    assert!(!text.contains("topsecretvalue123"));

    // The secret must not be inside .vars at all.
    let mut stack = vec![dir.join(".vars")];
    let mut found = false;
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if fs::read(&p)
                .map(|b| b.windows(17).any(|w| w == b"topsecretvalue123"))
                .unwrap_or(false)
            {
                found = true;
            }
        }
    }
    assert!(!found, "secret leaked into .vars");
    assert!(dir.join(".env").is_file());

    fs::remove_dir_all(dir.join("src")).unwrap();
    fs::remove_file(dir.join("README.md")).unwrap();

    let out = run(&dir, &["undo"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    // 3 restored files plus the .gitignore that init created.
    assert!(text.contains("restored 4 file(s)"), "{text}");
    assert!(text.contains("all restored files matched"), "{text}");
    assert_eq!(
        fs::read_to_string(dir.join("src/deep/data.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        "# demo\n"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn undo_keeps_the_pre_restore_version() {
    let dir = temp("backup");
    fs::write(dir.join("notes.txt"), "original\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());
    fs::write(dir.join("notes.txt"), "agent changed this\n").unwrap();

    let out = run(&dir, &["undo"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "original\n"
    );
    // Somewhere under backups the changed version is kept.
    let mut found = false;
    let mut stack = vec![dir.join(".vars/backups")];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if fs::read_to_string(&p)
                .map(|s| s == "agent changed this\n")
                .unwrap_or(false)
            {
                found = true;
            }
        }
    }
    assert!(found, "pre-restore content was not backed up");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn undo_rejects_a_path_outside_the_root() {
    let dir = temp("escape");
    let outside = temp("escape-out");
    fs::write(dir.join("safe.txt"), "safe\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());

    let id = snapshot_ids(&dir).last().unwrap().clone();
    let manifest_path = dir.join(".vars/snapshots").join(&id).join("manifest.v1");
    let mut text = fs::read_to_string(&manifest_path).unwrap();
    // Reuse a real blob hash, but point the path outside the root.
    let first = text
        .lines()
        .find(|l| l.starts_with("f\t"))
        .expect("a file entry")
        .to_string();
    let mut parts = first.split('\t');
    let sha = parts.nth(1).unwrap();
    let size = parts.next().unwrap();
    let mode = parts.next().unwrap();
    text.push_str(&format!("f\t{sha}\t{size}\t{mode}\t../escaped.txt\n"));
    fs::write(&manifest_path, text).unwrap();

    let out = run(&dir, &["undo", &id]);
    let text = stdout(&out);
    assert!(text.contains("failed: 1 path(s)"), "{text}");
    assert!(!dir.parent().unwrap().join("escaped.txt").exists());
    assert!(!outside.join("escaped.txt").exists());
    fs::remove_dir_all(&dir).ok();
    fs::remove_dir_all(&outside).ok();
}

#[test]
fn time_cap_stops_the_whole_process_tree() {
    let dir = temp("cap");
    write_agent(&dir);
    assert!(run(&dir, &["init"]).status.success());
    let started = Instant::now();
    let out = run(&dir, &["watch", "--time", "2", "--", "./agent.sh"]);
    let elapsed = started.elapsed();
    let text = stdout(&out);
    assert!(text.contains("time cap hit"), "{text}");
    assert!(text.contains("process tree stopped"), "{text}");
    assert_eq!(out.status.code(), Some(124), "{text}");
    assert!(elapsed < Duration::from_secs(20), "took {elapsed:?}");
    assert_ticks_stopped(&dir);
    assert_eq!(
        fs::read_dir(dir.join(".vars/runs")).unwrap().count(),
        0,
        "run record was not removed"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn vars_stop_kills_a_live_run() {
    let dir = temp("stop");
    write_agent(&dir);
    assert!(run(&dir, &["init"]).status.success());
    let mut child = Command::new(bin())
        .current_dir(&dir)
        .args(["watch", "--time", "120", "--", "./agent.sh"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    wait_for_ticks(&dir);
    assert_eq!(fs::read_dir(dir.join(".vars/runs")).unwrap().count(), 1);
    let out = run(&dir, &["stop"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("stopped 1 run(s)"),
        "{}",
        stdout(&out)
    );
    let status = child.wait().unwrap();
    assert!(status.code().is_some(), "watch did not exit");
    assert_ticks_stopped(&dir);
    assert_eq!(fs::read_dir(dir.join(".vars/runs")).unwrap().count(), 0);
    fs::remove_dir_all(&dir).ok();
}

#[allow(dead_code)]
fn _process_running_is_covered_by_agent_ticks(pid: i32) -> bool {
    process_running(pid)
}

#[test]
fn scrub_redacts_values_from_secret_files() {
    let dir = temp("scrub");
    assert!(run(&dir, &["init"]).status.success());
    fs::write(dir.join(".env"), "API_TOKEN=topsecretvalue123\n").unwrap();
    let log = dir.join("agent.log");
    fs::write(
        &log,
        "start\ncalling with topsecretvalue123\nretry topsecretvalue123\nend\n",
    )
    .unwrap();
    let out = run(&dir, &["scrub", "agent.log"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("replaced 2 occurrence(s)"), "{text}");
    let scrubbed = fs::read_to_string(&log).unwrap();
    assert!(!scrubbed.contains("topsecretvalue123"));
    assert_eq!(scrubbed.matches("[redacted]").count(), 2);
    assert_eq!(
        scrubbed,
        "start\ncalling with [redacted]\nretry [redacted]\nend\n"
    );
    // The backup lives in the gitignored state folder, not beside the log.
    let beside: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains("vars-backup"))
        .collect();
    assert!(
        beside.is_empty(),
        "a secret backup was left in the work tree"
    );
    let backups: Vec<_> = fs::read_dir(dir.join(".vars/backups/scrub"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(backups.len(), 1);
    assert!(fs::read_to_string(backups[0].path())
        .unwrap()
        .contains("topsecretvalue123"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn scrub_backup_is_not_snapshotted() {
    let dir = temp("scrubkeep");
    assert!(run(&dir, &["init"]).status.success());
    fs::write(dir.join(".env"), "TOKEN=topsecretvalue123\n").unwrap();
    fs::write(dir.join("agent.log"), "topsecretvalue123\n").unwrap();
    assert!(run(&dir, &["scrub", "agent.log"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());

    let mut found = false;
    let mut stack = vec![dir.join(".vars/snapshots")];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if fs::read(&p)
                .map(|b| b.windows(17).any(|w| w == b"topsecretvalue123"))
                .unwrap_or(false)
            {
                found = true;
            }
        }
    }
    assert!(!found, "the scrub backup was copied into a snapshot");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn cost_log_survives_and_the_spend_cap_trips() {
    let dir = temp("cost");
    assert!(run(&dir, &["init"]).status.success());
    fs::write(dir.join("cost.txt"), "cost 5.00\n").unwrap();
    let started = Instant::now();
    let out = run(
        &dir,
        &[
            "watch",
            "--cap",
            "2",
            "--cost-log",
            "cost.txt",
            "--",
            "sh",
            "-c",
            "sleep 10",
        ],
    );
    assert_eq!(out.status.code(), Some(124), "{}", stdout(&out));
    assert!(stdout(&out).contains("spend cap hit"), "{}", stdout(&out));
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(
        fs::read_to_string(dir.join("cost.txt")).unwrap(),
        "cost 5.00\n",
        "watch deleted or changed the user's cost file"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn time_cap_starts_when_the_agent_starts() {
    let dir = temp("capslow");
    write_agent(&dir);
    assert!(run(&dir, &["init"]).status.success());
    // A big tree makes the start snapshot slower than the cap.
    for d in 0..80 {
        let sub = dir.join("tree").join(format!("d{d:03}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..100 {
            fs::write(sub.join(format!("f{f:03}.txt")), "x".repeat(64)).unwrap();
        }
    }
    let out = run(&dir, &["watch", "--time", "2", "--", "./agent.sh"]);
    assert_eq!(out.status.code(), Some(124), "{}", stdout(&out));
    let ticks = fs::read_to_string(dir.join("fg-ticks.txt"))
        .unwrap()
        .lines()
        .count();
    assert!(
        ticks >= 8,
        "agent ran only {ticks} ticks; the cap counted the snapshot time"
    );
    assert_ticks_stopped(&dir);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn corrupted_manifest_never_panics() {
    let dir = temp("panic");
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());
    let id = snapshot_ids(&dir)[0].clone();
    let manifest = dir.join(".vars/snapshots").join(&id).join("manifest.v1");
    let mut text = fs::read_to_string(&manifest).unwrap();
    text.push_str("s\tsymlink (not followed)\t%€broken\n");
    fs::write(&manifest, text).unwrap();

    let out = run(&dir, &["snapshots"]);
    assert!(
        out.status.success(),
        "snapshots failed: {:?} {}",
        out.status,
        stderr(&out)
    );
    assert!(!stderr(&out).contains("panicked"));
    let out = run(&dir, &["undo", &id]);
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));
    assert!(out.status.code().is_some());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn corrupt_snapshot_is_reported() {
    let dir = temp("corrupt");
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());
    let id = snapshot_ids(&dir)[0].clone();
    fs::write(
        dir.join(".vars/snapshots").join(&id).join("manifest.v1"),
        "garbage\n",
    )
    .unwrap();
    let out = run(&dir, &["snapshots"]);
    assert!(out.status.success());
    assert!(stderr(&out).contains("unreadable"), "{}", stderr(&out));
    assert!(stderr(&out).contains(&id));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn snapshots_and_status_report_real_numbers() {
    let dir = temp("status");
    fs::write(dir.join("a.txt"), "hello\n").unwrap();
    assert!(run(&dir, &["init"]).status.success());
    assert!(run(&dir, &["watch", "--", "true"]).status.success());
    fs::write(dir.join("b.txt"), "world\n").unwrap();
    assert!(run(&dir, &["watch", "--", "true"]).status.success());

    let out = run(&dir, &["snapshots"]);
    let text = stdout(&out);
    assert!(text.contains("watch-start"), "{text}");
    assert!(text.contains("+1 ~0 -0"), "{text}");
    assert!(text.contains("total 2 snapshot(s)"), "{text}");

    let out = run(&dir, &["status"]);
    let text = stdout(&out);
    assert!(text.contains("last       "), "{text}");
    assert!(text.contains("runs       0 recorded, 0 alive"), "{text}");
    assert!(text.contains("snapshots  2"), "{text}");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn extra_arguments_are_rejected() {
    let dir = temp("args");
    assert!(run(&dir, &["init"]).status.success());
    for command in ["init", "snapshots", "status", "stop"] {
        let out = run(&dir, &[command, "extra"]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{command} accepted an extra arg"
        );
        assert!(
            stderr(&out).contains("takes no arguments"),
            "{command}: {}",
            stderr(&out)
        );
    }
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn failed_checkpoint_stops_the_agent_and_drops_the_record() {
    let dir = temp("checkpoint");
    assert!(run(&dir, &["init"]).status.success());
    fs::write(
        dir.join("agent.sh"),
        "#!/bin/sh\nsh -c 'while true; do echo bg >> bg-ticks.txt; sleep 0.1; done' &\nsleep 0.3\necho changed >> changed.txt\nwhile true; do echo fg >> fg-ticks.txt; sleep 0.1; done\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.join("agent.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let child = Command::new(bin())
        .current_dir(&dir)
        .args(["watch", "--checkpoint", "1", "--", "./agent.sh"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.join("changed.txt").is_file() {
        assert!(Instant::now() < deadline, "the agent never ran");
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        use std::os::unix::fs::PermissionsExt;
        let snaps = dir.join(".vars/snapshots");
        let mut perms = fs::metadata(&snaps).unwrap().permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&snaps, perms).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let snaps = dir.join(".vars/snapshots");
        let mut perms = fs::metadata(&snaps).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&snaps, perms).unwrap();
    }
    let err = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        // The checkpoint did not fail here (for example when running as root).
        eprintln!("skipped: checkpoint could not be made to fail");
        fs::remove_dir_all(&dir).ok();
        return;
    }
    assert!(err.contains("checkpoint snapshot failed"), "{err}");
    assert_eq!(
        fs::read_dir(dir.join(".vars/runs")).unwrap().count(),
        0,
        "the run record stayed after a stopped run"
    );
    assert_ticks_stopped(&dir);
    fs::remove_dir_all(&dir).ok();
}
