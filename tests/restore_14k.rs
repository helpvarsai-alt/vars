//! Delete a tree of about 14,000 small files, restore it, and check every
//! file and every checksum comes back.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_vars")
}

#[test]
fn restores_14k_files_with_matching_checksums() {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "vars-14k-{}-{}",
        std::process::id(),
        vars::util::now_unix()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("tree")).unwrap();

    let dirs = 140usize;
    let per_dir = 100usize;
    let total = dirs * per_dir;
    let mut expected: Vec<(PathBuf, String, String)> = Vec::with_capacity(total);
    for d in 0..dirs {
        let sub = dir.join("tree").join(format!("d{d:03}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..per_dir {
            let index = d * per_dir + f;
            let content = format!("file {index}\npayload {}\n", "x".repeat(index % 512 + 1));
            let path = sub.join(format!("f{f:03}.txt"));
            fs::write(&path, content.as_bytes()).unwrap();
            let sha = vars::hash::hash_reader(content.as_bytes()).unwrap().0;
            expected.push((path, content, sha));
        }
    }
    assert_eq!(expected.len(), 14_000);

    // A pre-existing .gitignore keeps the snapshot count at exactly 14,000.
    fs::write(dir.join(".gitignore"), "target\n").unwrap();
    assert!(Command::new(bin())
        .current_dir(&dir)
        .arg("init")
        .status()
        .unwrap()
        .success());

    let started = Instant::now();
    let watch = Command::new(bin())
        .current_dir(&dir)
        .args(["watch", "--", "true"])
        .output()
        .unwrap();
    let snapshot_secs = started.elapsed().as_secs_f64();
    assert!(
        watch.status.success(),
        "watch failed: {}",
        String::from_utf8_lossy(&watch.stderr)
    );
    let watch_out = String::from_utf8_lossy(&watch.stdout);
    // 14,000 files in the tree plus the .gitignore.
    assert!(watch_out.contains("14001 files"), "{watch_out}");

    // The agent deletes everything, including the parent tree folder.
    fs::remove_dir_all(dir.join("tree")).unwrap();
    assert!(!dir.join("tree").exists());

    let started = Instant::now();
    let undo = Command::new(bin())
        .current_dir(&dir)
        .arg("undo")
        .output()
        .unwrap();
    let restore_secs = started.elapsed().as_secs_f64();
    let undo_out = String::from_utf8_lossy(&undo.stdout);
    assert!(
        undo.status.success(),
        "undo failed: {}\n{}",
        undo_out,
        String::from_utf8_lossy(&undo.stderr)
    );
    assert!(undo_out.contains("restored 14001 file(s)"), "{undo_out}");
    assert!(
        undo_out.contains("all restored files matched"),
        "{undo_out}"
    );

    let mut checked = 0usize;
    for (path, content, sha) in &expected {
        let got = fs::read(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
        assert_eq!(
            got,
            content.as_bytes(),
            "content mismatch: {}",
            path.display()
        );
        let got_sha = vars::hash::hash_reader(&got[..]).unwrap().0;
        assert_eq!(&got_sha, sha, "checksum mismatch: {}", path.display());
        checked += 1;
    }
    assert_eq!(checked, 14_000);

    // A second undo must also work and keep another pre-restore backup.
    let again = Command::new(bin())
        .current_dir(&dir)
        .arg("undo")
        .output()
        .unwrap();
    assert!(again.status.success());
    let backups = fs::read_dir(dir.join(".vars/backups")).unwrap().count();
    assert!(backups >= 1, "no pre-restore backups kept");

    println!("14k restore: snapshot {snapshot_secs:.2}s, undo {restore_secs:.2}s, files {checked}");
    fs::remove_dir_all(&dir).ok();
}
