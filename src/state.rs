//! The `.vars` state folder and repo discovery.

use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::{err, Error, Result};

pub const STATE_DIR: &str = ".vars";

#[derive(Clone, Debug)]
pub struct State {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub config: Config,
}

impl State {
    /// Find the state folder by walking up from `cwd`; fall back to the git
    /// root, then to `cwd` itself.
    pub fn discover(cwd: &Path) -> Result<State> {
        let start = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        let root = find_root(&start);
        let dir = root.join(STATE_DIR);
        if !dir.is_dir() {
            return err(format!(
                "no .vars folder in {}. Run `vars init` first.",
                root.display()
            ));
        }
        let config = Config::load(&dir)?;
        Ok(State { root, dir, config })
    }

    pub fn init(cwd: &Path) -> Result<(State, bool)> {
        let start = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        let root = find_root(&start);
        let dir = root.join(STATE_DIR);
        let fresh = !dir.is_dir();
        fs::create_dir_all(dir.join("snapshots"))?;
        fs::create_dir_all(dir.join("runs"))?;
        fs::create_dir_all(dir.join("backups"))?;
        fs::create_dir_all(dir.join("tmp"))?;
        let config_path = dir.join(crate::config::FILE_NAME);
        if !config_path.exists() {
            let mut f = fs::File::create(&config_path)?;
            f.write_all(Config::default().render().as_bytes())?;
        }
        add_gitignore(&root, STATE_DIR)?;
        let config = Config::load(&dir)?;
        Ok((State { root, dir, config }, fresh))
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.dir.join("snapshots")
    }

    pub fn runs_dir(&self) -> PathBuf {
        self.dir.join("runs")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.dir.join("backups")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(self.snapshots_dir())?;
        fs::create_dir_all(self.runs_dir())?;
        fs::create_dir_all(self.backups_dir())?;
        fs::create_dir_all(self.tmp_dir())?;
        Ok(())
    }

    /// Snapshot ids, oldest first (ids sort by time).
    pub fn snapshot_ids(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let read = match fs::read_dir(self.snapshots_dir()) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ids),
            Err(e) => return Err(Error::Io(e)),
        };
        for entry in read.flatten() {
            let is_snapshot = entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && entry.path().join(crate::manifest::MANIFEST_NAME).is_file();
            if is_snapshot {
                ids.push(entry.file_name().to_string_lossy().to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    /// Total bytes held under `.vars` (snapshots, backups, tmp).
    pub fn disk_used(&self) -> u64 {
        crate::util::dir_size(&self.dir).unwrap_or(0)
    }

    pub fn rel_str(&self, rel: &[u8]) -> String {
        String::from_utf8_lossy(rel).to_string()
    }

    pub fn path_for(&self, rel: &[u8]) -> PathBuf {
        self.root.join(crate::util::bytes_to_path(rel))
    }

    #[allow(dead_code)]
    pub fn root_bytes(&self) -> Vec<u8> {
        self.root.as_os_str().as_bytes().to_vec()
    }
}

fn find_root(start: &Path) -> PathBuf {
    let mut cur = start.to_path_buf();
    let mut git_root = None;
    loop {
        if cur.join(STATE_DIR).is_dir() {
            return cur;
        }
        if git_root.is_none() && cur.join(".git").exists() {
            git_root = Some(cur.clone());
        }
        if !cur.pop() {
            break;
        }
    }
    git_root.unwrap_or_else(|| start.to_path_buf())
}

/// Add `.vars/` to the repo `.gitignore` once, creating the file if needed.
fn add_gitignore(root: &Path, entry: &str) -> Result<()> {
    let path = root.join(".gitignore");
    let line = format!("{entry}/");
    let existing = fs::read(&path).unwrap_or_default();
    let text = String::from_utf8_lossy(&existing).to_string();
    if text.lines().any(|l| l.trim() == line || l.trim() == entry) {
        return Ok(());
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(line.as_bytes());
    out.push(b'\n');
    fs::write(&path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_creates_state_and_gitignore() {
        let root = std::env::temp_dir().join(format!(
            "vars-state-{}-{}",
            std::process::id(),
            crate::util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let (state, fresh) = State::init(&root).unwrap();
        assert!(fresh);
        assert!(state.dir.is_dir());
        assert!(state.snapshots_dir().is_dir());
        let gitignore = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(gitignore.contains(".vars/"));
        // No duplicate line after a second init.
        State::init(&root).unwrap();
        let again = fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(again.matches(".vars/").count(), 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn discover_without_init_errors() {
        let root = std::env::temp_dir().join(format!(
            "vars-state-none-{}-{}",
            std::process::id(),
            crate::util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let err = State::discover(&root).unwrap_err().to_string();
        assert!(err.contains("vars init"));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ignores_state_dir_in_config() {
        let cfg = Config::default();
        assert!(cfg.is_ignored(".vars/snapshots/x", ".vars"));
    }
}
