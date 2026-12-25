use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::exit;

use vars::state::State;
use vars::watch::{self, WatchSpec};
use vars::{err, Result};

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("vars: {e}");
            2
        }
    };
    exit(code);
}

fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn run(args: &[OsString]) -> Result<i32> {
    let Some(first) = args.first() else {
        print_help();
        return Ok(0);
    };
    let command = first.to_string_lossy().to_string();
    let rest = &args[1..];
    match command.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            Ok(0)
        }
        "-V" | "--version" | "version" => {
            println!("vars {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "init" => {
            no_extra_args("init", rest)?;
            cmd_init()
        }
        "snapshot" => cmd_snapshot(rest),
        "hook" => cmd_hook(rest),
        "install-hooks" => cmd_install_hooks(rest),
        "uninstall-hooks" => cmd_uninstall_hooks(rest),
        "watch" => cmd_watch(rest),
        "snapshots" => {
            no_extra_args("snapshots", rest)?;
            cmd_snapshots()
        }
        "undo" => cmd_undo(rest),
        "stop" => {
            no_extra_args("stop", rest)?;
            cmd_stop()
        }
        "scrub" => cmd_scrub(rest),
        "status" => {
            no_extra_args("status", rest)?;
            cmd_status()
        }
        other => err(format!("unknown command '{other}'. Try `vars help`.")),
    }
}

fn no_extra_args(command: &str, args: &[OsString]) -> Result<()> {
    if let Some(extra) = args.first() {
        return err(format!(
            "{command} takes no arguments, got '{}'",
            extra.to_string_lossy()
        ));
    }
    Ok(())
}

fn cmd_init() -> Result<i32> {
    let (state, fresh) = State::init(&cwd())?;
    if fresh {
        println!("vars init: created {}", state.dir.display());
    } else {
        println!(
            "vars init: {} already exists; config kept",
            state.dir.display()
        );
    }
    println!("vars init: .vars/ is in .gitignore");
    println!();
    println!("Hook it up:");
    println!("  guard an agent session   vars watch --cap 2.00 -- claude");
    println!("  guard one shell step     vars watch -- <command>");
    println!("  undo the latest snapshot vars undo");
    println!("  stop a runaway run       vars stop");
    println!("  redact a log             vars scrub agent.log");
    println!();
    println!("Secrets are never copied into snapshots. Run `vars status` to check.");
    Ok(0)
}

fn cmd_watch(args: &[OsString]) -> Result<i32> {
    let spec = parse_watch(args)?;
    let state = State::discover(&cwd())?;
    watch::run(&state, &spec)
}

fn parse_watch(args: &[OsString]) -> Result<WatchSpec> {
    let mut spec = WatchSpec {
        agent: None,
        cap_dollars: None,
        cap_tokens: None,
        cap_secs: None,
        cost_log: None,
        checkpoint_secs: None,
        command: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let text = arg.to_string_lossy().to_string();
        if text == "--" {
            spec.command = args[i + 1..].to_vec();
            break;
        }
        if text == "--agent"
            || text == "--cap"
            || text == "--cap-tokens"
            || text == "--time"
            || text == "--checkpoint"
            || text == "--cost-log"
        {
            i += 1;
            let Some(value) = args.get(i) else {
                return err(format!("{text} needs a value"));
            };
            match text.as_str() {
                "--agent" => {
                    let v = value.to_string_lossy().to_string();
                    if v != "claude" && v != "codex" {
                        return err(format!("--agent must be claude or codex, got '{v}'"));
                    }
                    spec.agent = Some(v);
                }
                "--cap" => {
                    if spec.agent.as_deref() == Some("codex") {
                        spec.cap_tokens = Some(parse_number(value, "--cap")?);
                    } else {
                        spec.cap_dollars = Some(parse_money(value, "--cap")?);
                    }
                }
                "--cap-tokens" => spec.cap_tokens = Some(parse_number(value, "--cap-tokens")?),
                "--time" => spec.cap_secs = Some(parse_number(value, "--time")?),
                "--checkpoint" => spec.checkpoint_secs = Some(parse_number(value, "--checkpoint")?),
                _ => spec.cost_log = Some(PathBuf::from(value)),
            }
            i += 1;
            continue;
        }
        if text.starts_with("--") {
            return err(format!(
                "unknown option '{text}'. Put the command after `--`."
            ));
        }
        spec.command = args[i..].to_vec();
        break;
    }
    if spec.command.is_empty() {
        return err("no command given. Use: vars watch [--cap 2.00] -- <command>");
    }
    Ok(spec)
}

fn parse_money(value: &OsString, flag: &str) -> Result<f64> {
    let text = value.to_string_lossy();
    match text.trim().trim_start_matches('$').parse::<f64>() {
        Ok(v) if v >= 0.0 && v.is_finite() => Ok(v),
        _ => err(format!("{flag} needs a dollar amount, got '{text}'")),
    }
}

fn parse_number(value: &OsString, flag: &str) -> Result<u64> {
    let text = value.to_string_lossy();
    match text.trim().parse::<u64>() {
        Ok(v) if v > 0 => Ok(v),
        _ => err(format!(
            "{flag} needs a positive number of seconds, got '{text}'"
        )),
    }
}

fn cmd_snapshots() -> Result<i32> {
    let state = State::discover(&cwd())?;
    let loaded = vars::snapshot::list_with_errors(&state)?;
    for (id, why) in &loaded.errors {
        eprintln!("vars: warning: snapshot {id} is unreadable: {why}");
    }
    let snapshots = loaded.infos;
    if snapshots.is_empty() {
        println!("no snapshots yet. Run `vars watch -- <command>`.");
        return Ok(0);
    }
    println!(
        "{:<34} {:<21} {:<12} {:>7} {:>10}  CHANGED",
        "ID", "CREATED", "REASON", "FILES", "SIZE"
    );
    for snap in &snapshots {
        println!(
            "{:<34} {:<21} {:<12} {:>7} {:>10}  +{} ~{} -{}",
            snap.id,
            vars::util::format_utc(snap.created),
            snap.reason,
            snap.files,
            vars::util::human_bytes(snap.bytes),
            snap.added,
            snap.modified,
            snap.removed
        );
        if snap.skipped_secrets > 0 {
            println!(
                "{:<34} {:<21} {:<12} {:>7} {:>10}  skipped {} secret file(s)",
                "", "", "", "", "", snap.skipped_secrets
            );
        }
    }
    println!();
    println!(
        "total {} snapshot(s), {} on disk",
        snapshots.len(),
        vars::util::human_bytes(vars::snapshot::total_bytes(&state))
    );
    Ok(0)
}

fn cmd_undo(args: &[OsString]) -> Result<i32> {
    let mut spec: Option<String> = None;
    for arg in args {
        let text = arg.to_string_lossy().to_string();
        if text.starts_with('-') {
            return err(format!(
                "unknown option '{text}'. Use: vars undo [SNAPSHOT]"
            ));
        }
        if spec.is_some() {
            return err("undo takes one snapshot id at most");
        }
        spec = Some(text);
    }
    let state = State::discover(&cwd())?;
    let report = vars::undo::restore(&state, spec.as_deref())?;
    println!("vars undo: snapshot {}", report.snapshot_id);
    println!(
        "restored {} file(s), {} in {:.2}s",
        report.restored,
        vars::util::human_bytes(report.bytes),
        report.seconds
    );
    println!(
        "pre-restore backup: {} ({} file(s) saved)",
        report.backup_dir.display(),
        report.backed_up
    );
    if report.absent_before > 0 {
        println!(
            "{} file(s) were absent before the restore",
            report.absent_before
        );
    }
    if report.other_before > 0 {
        println!(
            "{} path(s) were not regular files before the restore",
            report.other_before
        );
    }
    if report.mismatches.is_empty() {
        println!("checksums: all restored files matched");
    } else {
        println!("checksums: {} mismatch(es)", report.mismatches.len());
        for line in report.mismatches.iter().take(20) {
            println!("  {line}");
        }
        if report.mismatches.len() > 20 {
            println!("  ... and {} more", report.mismatches.len() - 20);
        }
    }
    if !report.failures.is_empty() {
        println!("failed: {} path(s)", report.failures.len());
        for (path, why) in report.failures.iter().take(20) {
            println!("  {path}: {why}");
        }
    }
    if report.restored == 0 && !report.mismatches.is_empty() {
        return Ok(1);
    }
    Ok(0)
}

fn cmd_stop() -> Result<i32> {
    let state = State::discover(&cwd())?;
    let stopped = watch::stop_all(&state)?;
    if stopped == 0 {
        println!("vars stop: no live runs");
    } else {
        println!("vars stop: stopped {stopped} run(s)");
    }
    Ok(0)
}

fn cmd_scrub(args: &[OsString]) -> Result<i32> {
    let mut file: Option<PathBuf> = None;
    let mut extra: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let text = args[i].to_string_lossy().to_string();
        if text == "--secret-file" {
            i += 1;
            let Some(value) = args.get(i) else {
                return err("--secret-file needs a path");
            };
            extra.push(PathBuf::from(value));
        } else if text.starts_with('-') {
            return err(format!("unknown option '{text}'. Use: vars scrub FILE"));
        } else if file.is_some() {
            return err("scrub takes one file");
        } else {
            file = Some(PathBuf::from(&args[i]));
        }
        i += 1;
    }
    let Some(file) = file else {
        return err("no file given. Use: vars scrub FILE");
    };
    let state = State::discover(&cwd())?;
    let report = vars::scrub::scrub_file(&state, &file, &extra)?;
    if let Some(backup) = &report.backup {
        println!(
            "vars scrub: replaced {} occurrence(s) of {} secret value(s) in {}",
            report.replacements,
            report.values,
            file.display()
        );
        println!(
            "vars scrub: {} -> {}; backup at {}",
            vars::util::human_bytes(report.bytes_in),
            vars::util::human_bytes(report.bytes_out),
            backup.display()
        );
    } else {
        println!(
            "vars scrub: no secret values found (checked secret files in {}); {} left unchanged",
            state.root.display(),
            file.display()
        );
    }
    Ok(0)
}

fn cmd_status() -> Result<i32> {
    let state = State::discover(&cwd())?;
    vars::status::run(&state)?;
    Ok(0)
}

fn cmd_snapshot(args: &[OsString]) -> Result<i32> {
    let reason = match args.len() {
        0 => "manual".to_string(),
        1 => {
            let text = args[0].to_string_lossy().to_string();
            if text.starts_with('-') {
                return err(format!("unknown option '{text}'"));
            }
            text
        }
        _ => return err("snapshot takes at most one reason"),
    };
    let state = State::discover(&cwd())?;
    let m = vars::snapshot::create(&state, &reason)?;
    println!("vars snapshot: {} ({} files)", m.id, m.files);
    Ok(0)
}

fn cmd_hook(args: &[OsString]) -> Result<i32> {
    let sub = args.first().map(|a| a.to_string_lossy().to_string());
    let Some(sub) = sub else {
        return err("hook needs a subcommand: pre-tool-use or post-tool-use");
    };
    let state = match State::discover(&cwd()) {
        Ok(s) => s,
        Err(_) => return Ok(0),
    };
    // Hooks must never block the agent or read unbounded input.
    let mut buf = String::new();
    let _ = std::io::stdin().take(1_000_000).read_to_string(&mut buf);
    match sub.as_str() {
        "pre-tool-use" => {
            let risky = buf.contains("Write")
                || buf.contains("Edit")
                || buf.contains("Bash")
                || buf.contains("MultiEdit");
            if risky {
                let _ = vars::snapshot::try_create(&state, "hook-pre");
            }
        }
        "post-tool-use" => {
            let _ = vars::snapshot::try_create(&state, "hook-post");
        }
        _ => return err(format!("unknown hook '{sub}'")),
    }
    Ok(0)
}

fn cmd_install_hooks(args: &[OsString]) -> Result<i32> {
    let target = args.first().map(|a| a.to_string_lossy().to_string());
    if target.as_deref() == Some("codex") {
        println!("Codex has no stable hook file yet. Run these manually or in your wrapper:");
        println!("  vars snapshot before-risky-step");
        println!("  vars hook post-tool-use < tool-output.json");
        println!("Or set VARS_AUTO_SNAPSHOT=1 in the environment for tools with no hooks.");
        return Ok(0);
    }
    let dir = cwd().join(".claude");
    let path = dir.join("settings.json");
    let backup = dir.join("settings.json.vars-backup");
    fs::create_dir_all(&dir).map_err(vars::Error::Io)?;
    let config = r#"{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Write|Edit|MultiEdit|Bash",
        "hooks": [{ "type": "command", "command": "vars hook pre-tool-use" }]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "Write|Edit|MultiEdit|Bash",
        "hooks": [{ "type": "command", "command": "vars hook post-tool-use" }]
      }
    ]
  }
}
"#;
    if path.exists() && !backup.exists() {
        fs::copy(&path, &backup).map_err(vars::Error::Io)?;
    }
    // Do not overwrite an already installed hooks file on a second install.
    if path.exists()
        && fs::read_to_string(&path)
            .map(|s| s.contains("vars hook"))
            .unwrap_or(false)
    {
        println!(
            "vars install-hooks: already installed in {}",
            path.display()
        );
        return Ok(0);
    }
    fs::write(&path, config).map_err(vars::Error::Io)?;
    println!("vars install-hooks: wrote {}", path.display());
    println!("vars install-hooks: backup at {}", backup.display());
    Ok(0)
}

fn cmd_uninstall_hooks(_args: &[OsString]) -> Result<i32> {
    let dir = cwd().join(".claude");
    let path = dir.join("settings.json");
    let backup = dir.join("settings.json.vars-backup");
    if backup.exists() {
        fs::rename(&backup, &path).map_err(vars::Error::Io)?;
        println!("vars uninstall-hooks: restored {}", path.display());
    } else if path.exists() {
        fs::remove_file(&path).map_err(vars::Error::Io)?;
        println!("vars uninstall-hooks: removed {}", path.display());
    } else {
        println!("vars uninstall-hooks: nothing to do");
    }
    Ok(0)
}

fn print_help() {
    println!(
        "vars {} - local guard for AI coding agents",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("USAGE");
    println!("  vars init");
    println!("  vars watch [--agent claude|codex] [--cap N] [--cap-tokens N] [--time SECS] [--cost-log FILE] [--checkpoint SECS] -- COMMAND [ARGS...]");
    println!("  vars snapshots");
    println!("  vars undo [SNAPSHOT]");
    println!("  vars stop");
    println!("  vars scrub FILE [--secret-file FILE]...");
    println!("  vars status");
    println!();
    println!("One binary. No accounts. No network.");
    println!("State lives in .vars/ and is gitignored. Secret files are never copied.");
}
