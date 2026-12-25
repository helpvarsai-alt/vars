//! Path safety. No restore may write outside the watched root or follow a
//! symlink on the way to a write.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum SafetyError {
    Empty,
    Absolute,
    ParentEscape,
    OutsideRoot,
    SymlinkParent(PathBuf),
    NotADirectory(PathBuf),
    TargetIsDirectory(PathBuf),
}

impl fmt::Display for SafetyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SafetyError::Empty => write!(f, "empty relative path"),
            SafetyError::Absolute => write!(f, "absolute path is not allowed"),
            SafetyError::ParentEscape => write!(f, "path contains '..'"),
            SafetyError::OutsideRoot => write!(f, "path escapes the root"),
            SafetyError::SymlinkParent(p) => {
                write!(f, "symlink on the path: {}", p.display())
            }
            SafetyError::NotADirectory(p) => {
                write!(f, "not a directory: {}", p.display())
            }
            SafetyError::TargetIsDirectory(p) => {
                write!(f, "target is a directory: {}", p.display())
            }
        }
    }
}

/// True when the bytes form a safe relative path: no root, no `..`, no empty.
pub fn rel_is_safe(rel: &[u8]) -> bool {
    if rel.is_empty() || rel[0] == b'/' {
        return false;
    }
    rel.split(|b| *b == b'/')
        .all(|part| !part.is_empty() && part != b"." && part != b".." && !part.contains(&0))
}

fn path_from_bytes(rel: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(rel))
}

/// `.vars/` and `.git/` hold state and git metadata. A restore must never
/// write into them, even when a snapshot manifest names them.
pub fn is_protected(rel: &[u8]) -> bool {
    let first = rel.split(|b| *b == b'/').next().unwrap_or(rel);
    first == b".vars" || first == b".git"
}

/// Build a target path inside `root`, checking every existing parent for
/// symlinks and non-directories. The final component may not exist.
pub fn safe_target(root: &Path, rel: &[u8]) -> Result<PathBuf, SafetyError> {
    if rel.is_empty() {
        return Err(SafetyError::Empty);
    }
    if rel[0] == b'/' {
        return Err(SafetyError::Absolute);
    }
    if rel.split(|b| *b == b'/').any(|p| p == b"..") {
        return Err(SafetyError::ParentEscape);
    }
    if !rel_is_safe(rel) {
        return Err(SafetyError::Empty);
    }

    let rel_path = path_from_bytes(rel);
    let target = root.join(&rel_path);

    // Walk the parent chain from the root down.
    let mut prefix = root.to_path_buf();
    let components: Vec<_> = rel_path.components().collect();
    for (i, comp) in components.iter().enumerate() {
        if i == components.len() - 1 {
            break;
        }
        let std::path::Component::Normal(name) = comp else {
            return Err(SafetyError::ParentEscape);
        };
        prefix.push(name);
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SafetyError::SymlinkParent(prefix));
                }
                if !meta.is_dir() {
                    return Err(SafetyError::NotADirectory(prefix));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => break,
        }
    }

    if !target.starts_with(root) {
        return Err(SafetyError::OutsideRoot);
    }
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.is_dir() {
            return Err(SafetyError::TargetIsDirectory(target));
        }
    }
    Ok(target)
}

/// Create every missing parent of `target`, checking for symlinks as it goes.
pub fn ensure_parents(root: &Path, target: &Path) -> std::io::Result<()> {
    let parent = match target.parent() {
        Some(p) => p,
        None => return Ok(()),
    };
    if parent == root {
        return Ok(());
    }
    let rel = parent.strip_prefix(root).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "parent outside the root",
        )
    })?;
    let mut current = root.to_path_buf();
    for comp in rel.components() {
        let std::path::Component::Normal(name) = comp else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "unsafe component",
            ));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("symlink on the path: {}", current.display()),
                    ));
                }
                if !meta.is_dir() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!("not a directory: {}", current.display()),
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn tempdir(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "vars-safety-{tag}-{}-{}",
            std::process::id(),
            crate::util::now_unix()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn rejects_bad_rel_paths() {
        assert!(!rel_is_safe(b""));
        assert!(!rel_is_safe(b"/etc/passwd"));
        assert!(!rel_is_safe(b"../outside"));
        assert!(!rel_is_safe(b"a/../../outside"));
        assert!(!rel_is_safe(b"a//b"));
        assert!(!rel_is_safe(b"./a"));
        assert!(rel_is_safe(b"a/b/c.txt"));
        assert!(rel_is_safe(b".env.example"));
    }

    #[test]
    fn rejects_dotdot_targets() {
        let root = tempdir("dotdot");
        assert!(matches!(
            safe_target(&root, b"../escape"),
            Err(SafetyError::ParentEscape)
        ));
        assert!(matches!(
            safe_target(&root, b"/tmp/escape"),
            Err(SafetyError::Absolute)
        ));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_symlink_parent() {
        let root = tempdir("symlink");
        let outside = tempdir("symlink-out");
        symlink(&outside, root.join("link")).unwrap();
        let err = safe_target(&root, b"link/file.txt").unwrap_err();
        assert!(matches!(err, SafetyError::SymlinkParent(_)));
        // ensure_parents must refuse as well.
        assert!(ensure_parents(&root, &root.join("link/deep/file.txt")).is_err());
        assert!(!outside.join("deep").exists());
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn accepts_plain_nested_path() {
        let root = tempdir("plain");
        let target = safe_target(&root, b"a/b/c.txt").unwrap();
        assert_eq!(target, root.join("a/b/c.txt"));
        ensure_parents(&root, &target).unwrap();
        assert!(root.join("a/b").is_dir());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_directory_target() {
        let root = tempdir("dirtarget");
        fs::create_dir(root.join("thing")).unwrap();
        assert!(matches!(
            safe_target(&root, b"thing"),
            Err(SafetyError::TargetIsDirectory(_))
        ));
        fs::remove_dir_all(&root).ok();
    }
}
