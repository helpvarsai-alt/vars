//! Measured benchmark. Run with:
//!   cargo test --release --test bench -- --ignored --nocapture
//!
//! The numbers printed here are the only numbers the README is allowed to use.

use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use vars::state::State;

fn peak_rss_kb() -> u64 {
    // Linux: VmHWM. The whole test process, including the harness.
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.trim().trim_end_matches(" kB").parse().unwrap_or(0);
        }
    }
    0
}

#[test]
#[ignore]
fn bench_big_folder_restore() {
    let root: PathBuf = std::env::temp_dir().join(format!(
        "vars-bench-{}-{}",
        std::process::id(),
        vars::util::now_unix()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let dirs = 200usize;
    let per_dir = 100usize;
    let file_size = 4096usize;
    let payload = vec![b'z'; file_size];
    for d in 0..dirs {
        let sub = root.join("data").join(format!("d{d:03}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..per_dir {
            let mut content = payload.clone();
            let tag = format!("{d:03}/{f:03}");
            content[..tag.len()].copy_from_slice(tag.as_bytes());
            fs::write(sub.join(format!("f{f:03}.bin")), &content).unwrap();
        }
    }
    let files = dirs * per_dir;
    let source_bytes = (files * file_size) as u64;

    fs::write(root.join(".gitignore"), "target\n").unwrap();
    let state = State::init(&root).unwrap().0;

    let started = Instant::now();
    let manifest = vars::snapshot::create(&state, "bench").unwrap();
    let snapshot_secs = started.elapsed().as_secs_f64();
    // Plus the .gitignore file at the root.
    assert_eq!(manifest.files, files as u64 + 1);

    fs::remove_dir_all(root.join("data")).unwrap();

    let started = Instant::now();
    let report = vars::undo::restore(&state, None).unwrap();
    let restore_secs = started.elapsed().as_secs_f64();
    assert_eq!(report.restored, files + 1);
    assert!(report.mismatches.is_empty());

    let rss = peak_rss_kb();
    // Count the restored files to prove the tree is back.
    let mut count = 0;
    let mut stack = vec![root.join("data")];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                count += 1;
            }
        }
    }
    assert_eq!(count, files);

    println!("BENCH files={files} source_bytes={source_bytes}");
    println!("BENCH snapshot_secs={snapshot_secs:.2}");
    println!("BENCH restore_secs={restore_secs:.2}");
    println!(
        "BENCH restore_files_per_sec={:.0}",
        files as f64 / restore_secs
    );
    println!("BENCH peak_rss_kb={rss}");
    fs::remove_dir_all(&root).ok();
}
