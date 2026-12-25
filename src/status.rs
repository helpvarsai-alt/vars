//! One screen of state: last snapshot, live runs, disk used.

use crate::state::State;
use crate::util;
use crate::{watch, Result};

pub fn run(state: &State) -> Result<()> {
    println!("vars status");
    println!("root       {}", state.root.display());
    println!(
        "state      {} ({})",
        state.dir.display(),
        util::human_bytes(state.disk_used())
    );

    let loaded = crate::snapshot::list_with_errors(state)?;
    for (id, why) in &loaded.errors {
        println!("warning    snapshot {id} is unreadable: {why}");
    }
    let snapshots = loaded.infos;
    let snap_total = crate::snapshot::total_bytes(state);
    println!(
        "snapshots  {} ({})",
        snapshots.len(),
        util::human_bytes(snap_total)
    );
    match snapshots.first() {
        Some(last) => {
            println!(
                "last       {}  {}  {}  {} files  {}",
                last.id,
                util::format_utc(last.created),
                last.reason,
                last.files,
                util::human_bytes(last.bytes)
            );
            if last.skipped_secrets > 0 {
                println!("           skipped {} secret file(s)", last.skipped_secrets);
            }
        }
        None => println!("last       none yet"),
    }

    let runs = watch::list_runs(state);
    let alive: Vec<_> = runs.iter().filter(|r| watch::run_alive(r)).collect();
    println!("runs       {} recorded, {} alive", runs.len(), alive.len());
    for rec in alive {
        println!(
            "           {}  pid {}  started {}  {}",
            rec.id,
            rec.pid,
            util::format_utc(rec.started),
            rec.command
        );
    }

    if state.config.warn_total_bytes > 0 && snap_total >= state.config.warn_total_bytes {
        println!(
            "warning    snapshots are over the {} total; oldest are pruned",
            util::human_bytes(state.config.warn_total_bytes)
        );
    }
    Ok(())
}
