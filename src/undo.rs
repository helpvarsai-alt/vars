//! Restore from a snapshot. Current files are backed up first; every blob is
//! hashed before writing and every written file is hashed again.

use std::fs;
use std::io::{Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::hash;
use crate::manifest::Manifest;
use crate::safety;
use crate::state::State;
use crate::util;
use crate::{err, Result};

#[derive(Debug)]
pub struct RestoreReport {
    pub snapshot_id: String,
    pub restored: usize,
    pub bytes: u64,
    pub mismatches: Vec<String>,
    pub failures: Vec<(String, String)>,
    pub backed_up: usize,
    pub absent_before: usize,
    pub other_before: usize,
    pub backup_dir: PathBuf,
    pub seconds: f64,
}

/// Resolve a full id, a unique prefix, or `latest` / none.
pub fn resolve_id(state: &State, spec: Option<&str>) -> Result<String> {
    let ids = state.snapshot_ids()?;
    if ids.is_empty() {
        return err("no snapshots yet. Run `vars watch -- <command>` first.");
    }
    match spec {
        None | Some("") | Some("latest") => Ok(ids[ids.len() - 1].clone()),
        Some(wanted) => {
            let exact = ids.iter().find(|id| id.as_str() == wanted);
            if let Some(id) = exact {
                return Ok(id.clone());
            }
            let matches: Vec<&String> = ids.iter().filter(|id| id.starts_with(wanted)).collect();
            match matches.len() {
                0 => err(format!("no snapshot matches '{wanted}'")),
                1 => Ok(matches[0].clone()),
                _ => err(format!(
                    "'{wanted}' matches {} snapshots; use a longer prefix or the full id",
                    matches.len()
                )),
            }
        }
    }
}

pub fn restore(state: &State, spec: Option<&str>) -> Result<RestoreReport> {
    let started = Instant::now();
    let _lock = crate::lock::RepoLock::acquire(state)?;
    let id = resolve_id(state, spec)?;
    let snap_dir = state.snapshots_dir().join(&id);
    let manifest = Manifest::load(&snap_dir)?;

    let root_bytes = util::path_bytes(&state.root);
    if manifest.root != root_bytes {
        return err(format!(
            "snapshot {id} belongs to {}, not {}",
            String::from_utf8_lossy(&manifest.root),
            state.root.display()
        ));
    }

    let backup_dir = unique_backup_dir(state);
    fs::create_dir_all(backup_dir.join("files"))?;
    let mut notes = String::new();
    let mut backed_up = 0;
    let mut absent_before = 0;
    let mut other_before = 0;
    let mut failures: Vec<(String, String)> = Vec::new();
    let mut mismatches: Vec<String> = Vec::new();
    let mut planned: Vec<(usize, PathBuf)> = Vec::new();

    for (index, entry) in manifest.entries.iter().enumerate() {
        let rel_str = String::from_utf8_lossy(&entry.rel).to_string();
        if safety::is_protected(&entry.rel) {
            failures.push((
                rel_str,
                "protected path (.vars or .git) was not restored".to_string(),
            ));
            continue;
        }
        let target = match safety::safe_target(&state.root, &entry.rel) {
            Ok(p) => p,
            Err(e) => {
                failures.push((rel_str, e.to_string()));
                continue;
            }
        };
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() => {
                let backup_path = backup_dir
                    .join("files")
                    .join(util::bytes_to_path(&entry.rel));
                if let Some(parent) = backup_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                match fs::copy(&target, &backup_path) {
                    Ok(_) => backed_up += 1,
                    Err(e) => {
                        failures.push((rel_str.clone(), format!("backup failed: {e}")));
                        continue;
                    }
                }
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                other_before += 1;
                notes.push_str(&format!(
                    "symlink\t{}\t{}\n",
                    util::escape(&entry.rel),
                    util::escape(
                        fs::read_link(&target)
                            .map(|p| util::path_bytes(&p))
                            .unwrap_or_default()
                            .as_slice()
                    )
                ));
                let _ = meta;
            }
            Ok(_) => {
                other_before += 1;
                notes.push_str(&format!("other\t{}\n", util::escape(&entry.rel)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                absent_before += 1;
            }
            Err(e) => {
                failures.push((rel_str, format!("cannot stat: {e}")));
                continue;
            }
        }
        planned.push((index, target));
    }
    if !notes.is_empty() {
        fs::write(backup_dir.join("notes.txt"), notes.as_bytes())?;
    }

    let mut restored = 0;
    let mut bytes = 0u64;
    for (index, target) in planned {
        let entry = &manifest.entries[index];
        let rel_str = String::from_utf8_lossy(&entry.rel).to_string();
        let blob = snap_dir.join("files").join(util::bytes_to_path(&entry.rel));
        let mut blob_file = match util::open_regular_nofollow(&blob) {
            Ok(f) => f,
            Err(e) => {
                failures.push((rel_str, format!("cannot open snapshot blob: {e}")));
                continue;
            }
        };
        match hash::hash_reader(&mut blob_file) {
            Ok((sha, _)) if sha == entry.sha256 => {}
            Ok(_) => {
                mismatches.push(format!("{rel_str}: snapshot blob checksum mismatch"));
                continue;
            }
            Err(e) => {
                failures.push((rel_str, format!("cannot read snapshot blob: {e}")));
                continue;
            }
        }
        if blob_file.rewind().is_err() {
            failures.push((rel_str, "cannot re-read snapshot blob".to_string()));
            continue;
        }
        if let Err(e) = safety::ensure_parents(&state.root, &target) {
            failures.push((rel_str, e.to_string()));
            continue;
        }
        let tmp = target.with_file_name(format!(
            ".vars-restore-{}-{}.tmp",
            std::process::id(),
            index
        ));
        let write_result = (|| -> std::io::Result<u64> {
            let mut dst = fs::File::create(&tmp)?;
            let copied = std::io::copy(&mut blob_file, &mut dst)?;
            dst.flush()?;
            // Drop setuid, setgid and sticky bits from a restored file.
            fs::set_permissions(&tmp, fs::Permissions::from_mode(entry.mode & 0o777))?;
            fs::rename(&tmp, &target)?;
            Ok(copied)
        })();
        match write_result {
            Ok(copied) => match hash::hash_file(&target) {
                Ok((sha, size)) if sha == entry.sha256 && size == entry.size => {
                    restored += 1;
                    bytes += copied;
                }
                Ok((sha, _)) => {
                    mismatches.push(format!(
                        "{rel_str}: restored file checksum mismatch (want {}, got {sha})",
                        short_sha(&entry.sha256)
                    ));
                    let _ = fs::remove_file(&tmp);
                }
                Err(e) => {
                    mismatches.push(format!("{rel_str}: cannot verify restored file: {e}"));
                }
            },
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                failures.push((rel_str, format!("write failed: {e}")));
            }
        }
    }

    Ok(RestoreReport {
        snapshot_id: id,
        restored,
        bytes,
        mismatches,
        failures,
        backed_up,
        absent_before,
        other_before,
        backup_dir,
        seconds: started.elapsed().as_secs_f64(),
    })
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// Backup folders are named by the second; add a counter so two restores in
/// the same second never share a folder.
fn unique_backup_dir(state: &State) -> PathBuf {
    let base = format!("{}-pre-undo", util::stamp(util::now_unix()));
    let mut candidate = state.backups_dir().join(&base);
    let mut n = 2;
    while candidate.exists() {
        candidate = state.backups_dir().join(format!("{base}-{n}"));
        n += 1;
    }
    candidate
}

/// Restore a snapshot for tests: same code path, typed errors.
pub fn restore_path(state: &State, id: &str) -> Result<RestoreReport> {
    restore(state, Some(id))
}

#[allow(dead_code)]
pub fn target_for(root: &Path, rel: &[u8]) -> Result<PathBuf> {
    match safety::safe_target(root, rel) {
        Ok(p) => Ok(p),
        Err(e) => err(e.to_string()),
    }
}

#[allow(dead_code)]
pub fn rel_bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot;
    use std::os::unix::fs::PermissionsExt;

    fn setup(tag: &str) -> (PathBuf, State) {
        let root = std::env::temp_dir().join(format!(
            "vars-undo-{tag}-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let state = State::init(&root).unwrap().0;
        (root, state)
    }

    #[test]
    fn protected_paths_are_never_restored() {
        let (root, state) = setup("protected");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), "[core]\n").unwrap();
        fs::write(root.join("a.txt"), "a\n").unwrap();
        let m = snapshot::create(&state, "test").unwrap();
        let manifest_path = state
            .snapshots_dir()
            .join(&m.id)
            .join(crate::manifest::MANIFEST_NAME);
        let mut text = fs::read_to_string(&manifest_path).unwrap();
        let first = text
            .lines()
            .find(|l| l.starts_with("f\t"))
            .unwrap()
            .to_string();
        let mut parts = first.split('\t');
        let sha = parts.nth(1).unwrap().to_string();
        let size = parts.next().unwrap();
        let mode = parts.next().unwrap();
        for rel in [".vars/config.v1", ".git/config"] {
            text.push_str(&format!("f\t{sha}\t{size}\t{mode}\t{rel}\n"));
        }
        fs::write(&manifest_path, text).unwrap();

        let report = restore(&state, Some(&m.id)).unwrap();
        assert!(report
            .failures
            .iter()
            .any(|(p, why)| p == ".git/config" && why.contains("protected")));
        assert!(report
            .failures
            .iter()
            .any(|(p, why)| p == ".vars/config.v1" && why.contains("protected")));
        assert!(fs::read_to_string(state.dir.join(crate::config::FILE_NAME))
            .unwrap()
            .contains("max_file_bytes"));
        assert_eq!(
            fs::read_to_string(root.join(".git/config")).unwrap(),
            "[core]\n"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restore_drops_setuid_bits() {
        let (root, state) = setup("mode");
        let path = root.join("tool.sh");
        fs::write(&path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o4755)).unwrap();
        let m = snapshot::create(&state, "test").unwrap();
        fs::remove_file(&path).unwrap();

        let report = restore(&state, Some(&m.id)).unwrap();
        // tool.sh plus the .gitignore that init created.
        assert!(report.restored >= 1, "{report:?}");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o755);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn two_restores_keep_separate_backups() {
        let (root, state) = setup("backupdirs");
        fs::write(root.join("a.txt"), "v1\n").unwrap();
        let m = snapshot::create(&state, "test").unwrap();
        fs::write(root.join("a.txt"), "v2\n").unwrap();
        restore(&state, Some(&m.id)).unwrap();
        fs::write(root.join("a.txt"), "v3\n").unwrap();
        restore(&state, Some(&m.id)).unwrap();

        let dirs: Vec<PathBuf> = fs::read_dir(state.backups_dir())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert_eq!(dirs.len(), 2, "backups share a folder: {dirs:?}");
        let mut kept = String::new();
        for dir in &dirs {
            let path = dir.join("files/a.txt");
            if let Ok(text) = fs::read_to_string(path) {
                kept.push_str(&text);
            }
        }
        assert!(kept.contains("v2") && kept.contains("v3"), "kept: {kept}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restore_is_blocked_while_the_repo_lock_is_held() {
        let (root, state) = setup("lock");
        fs::write(root.join("a.txt"), "x\n").unwrap();
        snapshot::create(&state, "test").unwrap();
        let _lock = crate::lock::RepoLock::acquire(&state).unwrap();
        let err = restore(&state, None).unwrap_err().to_string();
        assert!(err.contains("another vars command"), "{err}");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn restore_replaces_a_symlink_without_writing_through_it() {
        let (root, state) = setup("symlinkleaf");
        let outside = std::env::temp_dir().join(format!(
            "vars-undo-outside-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("notes.txt"), "original\n").unwrap();
        let m = snapshot::create(&state, "test").unwrap();
        fs::remove_file(root.join("notes.txt")).unwrap();
        std::os::unix::fs::symlink(outside.join("victim.txt"), root.join("notes.txt")).unwrap();

        let report = restore(&state, Some(&m.id)).unwrap();
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(
            fs::read_to_string(root.join("notes.txt")).unwrap(),
            "original\n"
        );
        assert!(
            !outside.join("victim.txt").exists(),
            "restore wrote through the symlink"
        );
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn restore_handles_read_only_and_resized_files() {
        let (root, state) = setup("readonly");
        fs::write(root.join("a.txt"), "small\n").unwrap();
        let m = snapshot::create(&state, "test").unwrap();
        fs::write(root.join("a.txt"), "much longer content now\n").unwrap();
        fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o444)).unwrap();

        let report = restore(&state, Some(&m.id)).unwrap();
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "small\n");
        let backup = fs::read_to_string(report.backup_dir.join("files/a.txt")).unwrap();
        assert_eq!(backup, "much longer content now\n");
        fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o644)).ok();
        fs::remove_dir_all(&root).ok();
    }
}
