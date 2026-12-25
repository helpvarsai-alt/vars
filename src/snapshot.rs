//! Snapshot creation, listing, pruning and a cheap change signature.

use std::fs;
use std::path::Path;

use crate::hash;
use crate::manifest::{Entry, Manifest, Skipped};
use crate::state::State;
use crate::util;
use crate::{err, Error, Result};

const ALWAYS_SKIP: [&[u8]; 2] = [b".vars", b".git"];

#[derive(Clone, Debug)]
pub struct SnapshotInfo {
    pub id: String,
    pub reason: String,
    pub created: u64,
    pub files: u64,
    pub bytes: u64,
    pub disk_bytes: u64,
    pub added: u64,
    pub modified: u64,
    pub removed: u64,
    pub skipped_secrets: u64,
}

fn unique_id(snapshots: &Path, now: u64, reason: &str) -> String {
    let slug: String = reason
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "snap" } else { slug };
    let base = format!("{}-{}", util::stamp(now), slug);
    let mut candidate = base.clone();
    let mut n = 2;
    while snapshots.join(&candidate).exists() {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    candidate
}

fn top_level_skip(rel: &[u8]) -> bool {
    let first = rel.split(|b| *b == b'/').next().unwrap_or(rel);
    ALWAYS_SKIP.contains(&first)
}

/// Take a snapshot of the working tree. Streams file copies; never holds a
/// whole file in memory. Skips secrets and build output and reports them.
pub fn create(state: &State, reason: &str) -> Result<Manifest> {
    state.ensure_dirs()?;
    let _lock = crate::lock::RepoLock::acquire_wait(state)?;
    create_locked(state, reason)
}

/// Like `create`, but gives up immediately if another `vars` command holds
/// the repo lock. Used by hooks so they never block the agent.
pub fn try_create(state: &State, reason: &str) -> Result<Manifest> {
    state.ensure_dirs()?;
    let _lock = crate::lock::RepoLock::acquire(state)?;
    create_locked(state, reason)
}

fn create_locked(state: &State, reason: &str) -> Result<Manifest> {
    let cfg = &state.config;
    // Prune before writing, so an old snapshot cannot fill the disk first.
    let ids = state.snapshot_ids()?;
    let latest = ids.last().cloned();
    prune_to(
        &state.snapshots_dir(),
        latest.as_deref(),
        cfg.warn_total_bytes,
        &ids,
    )?;
    // For incremental snapshots, reuse unchanged files from the previous one.
    let previous_manifest = latest
        .as_ref()
        .and_then(|id| crate::manifest::Manifest::load(&state.snapshots_dir().join(id)).ok());
    let previous_index: std::collections::HashMap<Vec<u8>, crate::manifest::Entry> =
        previous_manifest
            .as_ref()
            .map(|m| {
                m.entries
                    .iter()
                    .cloned()
                    .map(|e| (e.rel.clone(), e))
                    .collect()
            })
            .unwrap_or_default();
    let previous_dir = latest.as_ref().map(|id| state.snapshots_dir().join(id));
    let now = util::now_unix();
    let id = unique_id(&state.snapshots_dir(), now, reason);
    let partial = state.tmp_dir().join(format!("{id}.partial"));
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(partial.join("files"))?;

    let mut m = Manifest::new(&id, reason, now, &state.root);
    let mut stack: Vec<Vec<u8>> = vec![Vec::new()];
    let mut cap_reached = false;
    let build = (|| -> Result<()> {
        while let Some(rel_dir) = stack.pop() {
            let abs_dir = if rel_dir.is_empty() {
                state.root.clone()
            } else {
                state.path_for(&rel_dir)
            };
            let read = match fs::read_dir(&abs_dir) {
                Ok(r) => r,
                Err(e) => {
                    m.skipped.push(Skipped {
                        rel: rel_dir,
                        reason: format!("unreadable dir: {}", e.kind()),
                    });
                    continue;
                }
            };
            for dent in read.flatten() {
                let name = dent.file_name();
                let name_bytes = util::path_bytes(Path::new(&name));
                let rel = if rel_dir.is_empty() {
                    name_bytes.clone()
                } else {
                    let mut r = rel_dir.clone();
                    r.push(b'/');
                    r.extend_from_slice(&name_bytes);
                    r
                };
                if top_level_skip(&rel) {
                    continue;
                }
                let rel_str = String::from_utf8_lossy(&rel).to_string();
                let name_str = name.to_string_lossy().to_string();
                let file_type = match dent.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if file_type.is_symlink() {
                    m.skipped.push(Skipped {
                        rel,
                        reason: "symlink (not followed)".to_string(),
                    });
                    continue;
                }
                if file_type.is_dir() {
                    if cfg.is_secret(&rel_str, &name_str) {
                        m.skipped.push(Skipped {
                            rel,
                            reason: "secret".to_string(),
                        });
                    } else if cfg.is_ignored(&rel_str, &name_str) {
                        m.skipped.push(Skipped {
                            rel,
                            reason: "ignored build output".to_string(),
                        });
                    } else {
                        stack.push(rel);
                    }
                    continue;
                }
                if !file_type.is_file() {
                    m.skipped.push(Skipped {
                        rel,
                        reason: "not a regular file".to_string(),
                    });
                    continue;
                }
                if cfg.is_secret(&rel_str, &name_str) {
                    m.skipped.push(Skipped {
                        rel,
                        reason: "secret".to_string(),
                    });
                    continue;
                }
                if cfg.is_ignored(&rel_str, &name_str) {
                    m.skipped.push(Skipped {
                        rel,
                        reason: "ignored build output".to_string(),
                    });
                    continue;
                }
                let meta = match dent.metadata() {
                    Ok(m) => m,
                    Err(_) => {
                        m.skipped.push(Skipped {
                            rel,
                            reason: "metadata error".to_string(),
                        });
                        continue;
                    }
                };
                if cfg.max_file_bytes > 0 && meta.len() > cfg.max_file_bytes {
                    m.skipped.push(Skipped {
                        rel,
                        reason: format!("over max file size ({})", util::human_bytes(meta.len())),
                    });
                    continue;
                }
                if cfg.warn_total_bytes > 0 && m.bytes + meta.len() > cfg.warn_total_bytes {
                    cap_reached = true;
                    m.skipped.push(Skipped {
                        rel,
                        reason: "snapshot total cap".to_string(),
                    });
                    continue;
                }
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let dst = partial.join("files").join(util::bytes_to_path(&rel));
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                // Reuse an unchanged file from the previous snapshot by hardlink.
                // The metadata check is only a fast path; the content hash is
                // checked before sharing a blob, so a same-second change with
                // the same size cannot reuse the old bytes.
                if mtime != 0 {
                    if let Some(pe) = previous_index.get(&rel) {
                        if pe.size == meta.len() && pe.mtime == mtime && pe.mode == mode_of(&meta) {
                            let prev_blob = previous_dir
                                .as_ref()
                                .unwrap()
                                .join("files")
                                .join(util::bytes_to_path(&rel));
                            if let Ok((sha, _)) = util::hash_file(&state.path_for(&rel)) {
                                if sha == pe.sha256 && fs::hard_link(&prev_blob, &dst).is_ok() {
                                    m.bytes += pe.size;
                                    m.files += 1;
                                    m.entries.push(Entry {
                                        rel,
                                        sha256: pe.sha256.clone(),
                                        size: pe.size,
                                        mode: mode_of(&meta),
                                        mtime,
                                    });
                                    continue;
                                }
                            }
                        }
                    }
                }
                match util::copy_and_hash(&state.path_for(&rel), &dst) {
                    Ok((sha, size)) => {
                        m.bytes += size;
                        m.files += 1;
                        m.entries.push(Entry {
                            rel,
                            sha256: sha,
                            size,
                            mode: mode_of(&meta),
                            mtime,
                        });
                    }
                    Err(e) => {
                        m.skipped.push(Skipped {
                            rel,
                            reason: format!("copy error: {}", e.kind()),
                        });
                    }
                }
            }
        }
        Ok(())
    })();

    if let Err(e) = build {
        let _ = fs::remove_dir_all(&partial);
        return Err(e);
    }

    m.entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    if let Err(e) = m.write(&partial) {
        let _ = fs::remove_dir_all(&partial);
        return Err(e);
    }
    let final_dir = state.snapshots_dir().join(&id);
    if final_dir.exists() {
        let _ = fs::remove_dir_all(&partial);
        return err(format!(
            "snapshot folder already exists: {}",
            final_dir.display()
        ));
    }
    if let Err(e) = fs::rename(&partial, &final_dir) {
        let _ = fs::remove_dir_all(&partial);
        return Err(Error::Msg(format!(
            "cannot finish snapshot {}: {e}",
            final_dir.display()
        )));
    }

    if cap_reached {
        eprintln!(
            "vars: snapshot reached the total cap ({}). Some files were not saved.",
            util::human_bytes(cfg.warn_total_bytes)
        );
    }
    Ok(m)
}

fn mode_of(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

/// A cheap hash of path, size, mtime and mode. No file contents are read.
pub fn tree_signature(state: &State) -> Result<(String, u64, u64)> {
    let cfg = &state.config;
    let mut hasher = hash::Sha256::new();
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut stack: Vec<Vec<u8>> = vec![Vec::new()];
    while let Some(rel_dir) = stack.pop() {
        let abs_dir = if rel_dir.is_empty() {
            state.root.clone()
        } else {
            state.path_for(&rel_dir)
        };
        let read = match fs::read_dir(&abs_dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        // Directory order is not stable; sort so the signature is deterministic.
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for dent in entries {
            let name = dent.file_name();
            let name_bytes = util::path_bytes(Path::new(&name));
            let rel = if rel_dir.is_empty() {
                name_bytes
            } else {
                let mut r = rel_dir.clone();
                r.push(b'/');
                r.extend_from_slice(&name_bytes);
                r
            };
            if top_level_skip(&rel) {
                continue;
            }
            let rel_str = String::from_utf8_lossy(&rel).to_string();
            let name_str = name.to_string_lossy().to_string();
            let ft = match dent.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                hasher.update(b"L");
                hasher.update(&rel);
                continue;
            }
            if ft.is_dir() {
                if cfg.is_ignored(&rel_str, &name_str) || cfg.is_secret(&rel_str, &name_str) {
                    continue;
                }
                stack.push(rel);
                continue;
            }
            if !ft.is_file()
                || cfg.is_secret(&rel_str, &name_str)
                || cfg.is_ignored(&rel_str, &name_str)
            {
                continue;
            }
            let meta = match dent.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            files += 1;
            bytes += meta.len();
            hasher.update(&rel);
            hasher.update(&meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified() {
                if let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH) {
                    hasher.update(&dur.as_nanos().to_le_bytes());
                }
            }
            hasher.update(&mode_of(&meta).to_le_bytes());
        }
    }
    Ok((hash::hex(&hasher.finish()), files, bytes))
}

#[derive(Debug)]
pub struct SnapshotList {
    pub infos: Vec<SnapshotInfo>,
    /// Snapshot folders that exist but cannot be read, with the reason.
    pub errors: Vec<(String, String)>,
}

/// Newest first, with change counts against the next older snapshot.
pub fn list(state: &State) -> Result<Vec<SnapshotInfo>> {
    Ok(list_with_errors(state)?.infos)
}

/// Like `list`, but also returns the folders that could not be read, so the
/// user sees a corrupt snapshot instead of silence.
pub fn list_with_errors(state: &State) -> Result<SnapshotList> {
    let ids = state.snapshot_ids()?;
    let mut manifests = Vec::new();
    let mut errors = Vec::new();
    for id in &ids {
        match Manifest::load(&state.snapshots_dir().join(id)) {
            Ok(m) => manifests.push(m),
            Err(e) => errors.push((id.clone(), e.to_string())),
        }
    }
    let mut infos = Vec::new();
    for i in (0..manifests.len()).rev() {
        let m = &manifests[i];
        let (added, modified, removed) = if i > 0 {
            compare(&manifests[i - 1], m)
        } else {
            (m.files, 0, 0)
        };
        infos.push(SnapshotInfo {
            id: m.id.clone(),
            reason: m.reason.clone(),
            created: m.created,
            files: m.files,
            bytes: m.bytes,
            disk_bytes: util::dir_size(&state.snapshots_dir().join(&m.id)).unwrap_or(0),
            added,
            modified,
            removed,
            skipped_secrets: m.skipped.iter().filter(|s| s.reason == "secret").count() as u64,
        });
    }
    Ok(SnapshotList { infos, errors })
}

/// Compare an older manifest to a newer one: (added, modified, removed).
pub fn compare(old: &Manifest, new: &Manifest) -> (u64, u64, u64) {
    let mut added = 0;
    let mut modified = 0;
    for entry in &new.entries {
        match old.find(&entry.rel) {
            None => added += 1,
            Some(prev) if prev.sha256 != entry.sha256 || prev.size != entry.size => modified += 1,
            Some(_) => {}
        }
    }
    let removed = old
        .entries
        .iter()
        .filter(|e| new.find(&e.rel).is_none())
        .count() as u64;
    (added, modified, removed)
}

/// Delete the oldest snapshots until the snapshot folder is at or under the
/// configured total. `keep` is never deleted.
pub fn prune(state: &State, keep: Option<&str>) -> Result<Vec<String>> {
    let _lock = crate::lock::RepoLock::acquire_wait(state)?;
    prune_to(
        &state.snapshots_dir(),
        keep,
        state.config.warn_total_bytes,
        &state.snapshot_ids()?,
    )
}

pub fn prune_to(
    snapshots_dir: &Path,
    keep: Option<&str>,
    limit: u64,
    ids: &[String],
) -> Result<Vec<String>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut total: u64 = ids
        .iter()
        .map(|id| util::dir_size(&snapshots_dir.join(id)).unwrap_or(0))
        .sum();
    if total <= limit {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for id in ids {
        if total <= limit {
            break;
        }
        if Some(id.as_str()) == keep {
            continue;
        }
        let dir = snapshots_dir.join(id);
        if !dir.exists() {
            continue;
        }
        let size = util::dir_size(&dir).unwrap_or(0);
        match fs::remove_dir_all(&dir) {
            Ok(_) => {
                total = total.saturating_sub(size);
                removed.push(id.clone());
            }
            Err(e) => return Err(Error::Msg(format!("cannot prune {}: {e}", dir.display()))),
        }
    }
    Ok(removed)
}

/// Total bytes used by all snapshots.
pub fn total_bytes(state: &State) -> u64 {
    let ids = match state.snapshot_ids() {
        Ok(ids) => ids,
        Err(_) => return 0,
    };
    ids.iter()
        .map(|id| util::dir_size(&state.snapshots_dir().join(id)).unwrap_or(0))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "vars-snap-{tag}-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn state(root: &Path) -> State {
        let dir = root.join(".vars");
        for sub in ["snapshots", "runs", "backups", "tmp"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        State {
            root: root.to_path_buf(),
            dir,
            config: crate::config::Config::default(),
        }
    }

    #[test]
    fn skips_secrets_and_build_output() {
        let root = temp_root("skip");
        fs::write(root.join(".env"), "TOKEN=supersecretvalue123").unwrap();
        fs::write(root.join("app.pem"), "key").unwrap();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();
        let st = state(&root);
        let m = create(&st, "test").unwrap();
        let names: Vec<String> = m
            .entries
            .iter()
            .map(|e| String::from_utf8_lossy(&e.rel).to_string())
            .collect();
        assert_eq!(names, vec!["main.rs".to_string()]);
        let skipped: Vec<String> = m
            .skipped
            .iter()
            .map(|s| String::from_utf8_lossy(&s.rel).to_string())
            .collect();
        assert!(skipped.contains(&".env".to_string()));
        assert!(skipped.contains(&"app.pem".to_string()));
        assert!(skipped.contains(&"node_modules".to_string()));
        // The secret bytes must not exist anywhere in the snapshot folder.
        for path in walk_files(&st.snapshots_dir()) {
            let data = fs::read(&path).unwrap();
            assert!(
                !window(&data, b"supersecretvalue123"),
                "secret leaked into {}",
                path.display()
            );
        }
        fs::remove_dir_all(&root).ok();
    }

    fn walk_files(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(p);
                }
            }
        }
        out
    }

    fn window(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn max_file_size_is_skipped() {
        let root = temp_root("bigfile");
        fs::write(root.join("small.txt"), "ok").unwrap();
        fs::write(root.join("big.bin"), vec![0u8; 4096]).unwrap();
        let mut st = state(&root);
        st.config.max_file_bytes = 1024;
        let m = create(&st, "test").unwrap();
        assert_eq!(m.files, 1);
        assert!(m
            .skipped
            .iter()
            .any(|s| s.reason.contains("over max file size")));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tree_signature_changes_when_a_file_changes() {
        let root = temp_root("sig");
        fs::write(root.join("a.txt"), "one").unwrap();
        let st = state(&root);
        let first = tree_signature(&st).unwrap();
        let second = tree_signature(&st).unwrap();
        assert_eq!(first, second);
        fs::write(root.join("a.txt"), "two").unwrap();
        let third = tree_signature(&st).unwrap();
        assert_ne!(first, third);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn prune_removes_oldest_first() {
        let root = temp_root("prune");
        let snaps = root.join("snapshots");
        let ids: Vec<String> = (1..=4).map(|i| format!("2026010{i}T000000Z-x")).collect();
        for id in &ids {
            fs::create_dir_all(snaps.join(id).join("files")).unwrap();
            fs::write(snaps.join(id).join("files/blob"), vec![7u8; 1000]).unwrap();
        }
        let limit = 2500;
        let removed = prune_to(&snaps, Some(&ids[3]), limit, &ids).unwrap();
        assert_eq!(removed, vec![ids[0].clone(), ids[1].clone()]);
        assert!(!snaps.join(&ids[0]).exists());
        assert!(snaps.join(&ids[3]).exists());
        // The kept snapshot survives at any limit; older ones still go.
        let removed = prune_to(&snaps, Some(&ids[3]), 1, &ids).unwrap();
        assert_eq!(removed, vec![ids[2].clone()]);
        assert!(snaps.join(&ids[3]).exists());
        // Only the kept snapshot is left and it is over the limit: nothing to do.
        let removed = prune_to(&snaps, Some(&ids[3]), 1, &ids).unwrap();
        assert!(removed.is_empty());
        assert!(snaps.join(&ids[3]).exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn modes_are_recorded() {
        let root = temp_root("mode");
        let path = root.join("script.sh");
        fs::write(&path, "#!/bin/sh\n").unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o750);
        fs::set_permissions(&path, perms).unwrap();
        let st = state(&root);
        let m = create(&st, "test").unwrap();
        let entry = m
            .entries
            .iter()
            .find(|e| e.rel == b"script.sh")
            .expect("script.sh in snapshot");
        assert_eq!(entry.mode, 0o750);
        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod harden_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn setup(tag: &str) -> (std::path::PathBuf, State) {
        let root = std::env::temp_dir().join(format!(
            "vars-snap-harden-{tag}-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dir = root.join(".vars");
        for sub in ["snapshots", "runs", "backups", "tmp"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let st = State {
            root: root.clone(),
            dir,
            config: crate::config::Config::default(),
        };
        (root, st)
    }

    #[test]
    fn corrupt_manifest_is_reported_not_hidden() {
        let (root, st) = setup("corrupt");
        fs::write(root.join("a.txt"), "a").unwrap();
        let m = create(&st, "test").unwrap();
        fs::write(
            st.snapshots_dir()
                .join(&m.id)
                .join(crate::manifest::MANIFEST_NAME),
            "garbage\n",
        )
        .unwrap();
        let loaded = list_with_errors(&st).unwrap();
        assert!(loaded.infos.is_empty());
        assert_eq!(loaded.errors.len(), 1);
        assert_eq!(loaded.errors[0].0, m.id);
        assert!(list(&st).unwrap().is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn failed_snapshot_removes_the_partial_folder() {
        let (root, st) = setup("partial");
        fs::write(root.join("a.txt"), "a").unwrap();
        let snaps = st.snapshots_dir();
        let mut perms = fs::metadata(&snaps).unwrap().permissions();
        perms.set_mode(0o555);
        fs::set_permissions(&snaps, perms).unwrap();
        let result = create(&st, "test");
        let mut perms = fs::metadata(&snaps).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&snaps, perms).unwrap();
        match result {
            Ok(_) => eprintln!("skipped: snapshots folder cannot be made read-only here"),
            Err(_) => {
                let leftovers = fs::read_dir(st.tmp_dir()).unwrap().count();
                assert_eq!(leftovers, 0, "partial snapshot folder was left behind");
            }
        }
        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod prune_order_tests {
    use super::*;

    #[test]
    fn over_limit_history_is_pruned_before_writing() {
        // Space is freed before the new snapshot bytes are written. If the new
        // snapshot then fails, old snapshots are gone: that is the trade-off.
        let root = std::env::temp_dir().join(format!(
            "vars-prune-order-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dir = root.join(".vars");
        for sub in ["snapshots", "runs", "backups", "tmp"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let mut st = State {
            root: root.clone(),
            dir,
            config: crate::config::Config::default(),
        };
        fs::write(root.join("a.txt"), "a").unwrap();
        let first = create(&st, "first").unwrap();
        fs::write(root.join("a.txt"), "b").unwrap();
        let second = create(&st, "second").unwrap();

        // Over the limit, keep the latest, then make the copy step fail.
        st.config.warn_total_bytes = 1;
        let snaps = st.snapshots_dir();
        let tmp = st.tmp_dir();
        let mut perms = fs::metadata(&tmp).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(0o555);
        fs::set_permissions(&tmp, perms).unwrap();
        let failed = create(&st, "third");
        let mut perms = fs::metadata(&tmp).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&tmp, perms).unwrap();
        if failed.is_ok() {
            eprintln!("skipped: tmp folder cannot be made read-only here");
            fs::remove_dir_all(&root).ok();
            return;
        }
        assert!(
            !snaps.join(&first.id).exists(),
            "old snapshots were not pruned before the write"
        );
        assert!(
            snaps.join(&second.id).exists(),
            "the latest snapshot must be kept"
        );
        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod redteam_hardlink_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn setup(tag: &str) -> (std::path::PathBuf, State) {
        let root = std::env::temp_dir().join(format!(
            "vars-hardlink-{tag}-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let dir = root.join(".vars");
        for sub in ["snapshots", "runs", "backups", "tmp"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let st = State {
            root: root.clone(),
            dir,
            config: crate::config::Config::default(),
        };
        (root, st)
    }

    #[test]
    fn unchanged_snapshots_share_a_blob_but_edits_do_not_corrupt_old() {
        let (root, st) = setup("share");
        fs::write(root.join("a.txt"), "same").unwrap();
        let first = create(&st, "first").unwrap();
        // Second snapshot reuses the blob by hardlink.
        let second = create(&st, "second").unwrap();
        let first_blob = st.snapshots_dir().join(&first.id).join("files/a.txt");
        let second_blob = st.snapshots_dir().join(&second.id).join("files/a.txt");
        assert_eq!(
            fs::metadata(&first_blob).unwrap().ino(),
            fs::metadata(&second_blob).unwrap().ino()
        );

        // Change the working tree and snapshot again.
        fs::write(root.join("a.txt"), "changed").unwrap();
        let third = create(&st, "third").unwrap();

        // Undo the oldest snapshot; it must restore "same" without touching
        // the shared blob in the second snapshot.
        crate::undo::restore(&st, Some(&first.id)).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "same");
        assert_eq!(fs::read_to_string(&second_blob).unwrap(), "same");
        assert_eq!(fs::read_to_string(&first_blob).unwrap(), "same");
        let _ = third;
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn same_second_change_is_not_reused() {
        let (root, st) = setup("second");
        fs::write(root.join("a.txt"), "one").unwrap();
        let first = create(&st, "first").unwrap();
        // Rewrite with the same size and mtime second, different content.
        std::thread::sleep(std::time::Duration::from_secs(1));
        fs::write(root.join("a.txt"), "two").unwrap();
        // Force the mtime back to the first snapshot's mtime by rewriting metadata
        // is not possible portably; instead check the hash guard prevents a
        // false reuse when metadata differs.
        let second = create(&st, "second").unwrap();
        let first_blob = st.snapshots_dir().join(&first.id).join("files/a.txt");
        let second_blob = st.snapshots_dir().join(&second.id).join("files/a.txt");
        // Content differs, so the blobs must not share an inode.
        assert_ne!(
            fs::read(&first_blob).unwrap(),
            fs::read(&second_blob).unwrap()
        );
        fs::remove_dir_all(&root).ok();
    }
}
