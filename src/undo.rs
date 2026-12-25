//! Restore from a snapshot. Current files are backed up first; every blob is
//! hashed before writing and every written file is hashed again.

use std::fs;
use std::io::Write;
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

    let backup_dir = state
        .backups_dir()
        .join(format!("{}-pre-undo", util::stamp(util::now_unix())));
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
        match hash::hash_file(&blob) {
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
            let mut src = fs::File::open(&blob)?;
            let mut dst = fs::File::create(&tmp)?;
            let copied = std::io::copy(&mut src, &mut dst)?;
            dst.flush()?;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(entry.mode))?;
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
                        &entry.sha256[..12.min(entry.sha256.len())]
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
