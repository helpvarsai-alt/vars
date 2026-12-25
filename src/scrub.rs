//! Redact exact secret values from a local log file, streaming.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::state::State;
use crate::util;
use crate::{err, Error, Result};

pub const MARKER: &[u8] = b"[redacted]";

#[derive(Debug)]
pub struct ScrubReport {
    pub replacements: usize,
    pub values: usize,
    pub backup: Option<PathBuf>,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// Collect exact secret values from secret-pattern files in the repo and from
/// explicit files. Only values at or above `min_secret_len` are used.
pub fn collect_values(state: &State, extra: &[PathBuf]) -> Result<Vec<Vec<u8>>> {
    let mut values: BTreeSet<Vec<u8>> = BTreeSet::new();
    let mut stack: Vec<PathBuf> = vec![state.root.clone()];
    while let Some(dir) = stack.pop() {
        let read = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for dent in read.flatten() {
            let path = dent.path();
            let ft = match dent.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = dent.file_name();
                let name = name.to_string_lossy().to_string();
                if name == ".vars" || name == ".git" {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(&state.root) {
                    let rel = rel.to_string_lossy().to_string();
                    if state.config.is_ignored(&rel, &name) {
                        continue;
                    }
                }
                stack.push(path);
                continue;
            }
            let Ok(rel) = path.strip_prefix(&state.root) else {
                continue;
            };
            let rel = rel.to_string_lossy().to_string();
            let name = dent.file_name().to_string_lossy().to_string();
            if !state.config.is_secret(&rel, &name) {
                continue;
            }
            if dent
                .metadata()
                .map(|m| m.len() > 4 * 1024 * 1024)
                .unwrap_or(true)
            {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                for value in parse_secret_text(&text, state.config.min_secret_len) {
                    values.insert(value);
                }
                // Key files have no KEY=value lines. Every real line of them
                // is secret material (a PEM body, a token), so collect those
                // lines too; the BEGIN and END markers alone are not secrets.
                if key_material(&name) {
                    for line in text.lines() {
                        let line = line.trim();
                        if line.len() >= state.config.min_secret_len && !line.starts_with("-----") {
                            values.insert(line.as_bytes().to_vec());
                        }
                    }
                }
            }
        }
    }
    for path in extra {
        let text = fs::read_to_string(path)
            .map_err(|e| Error::Msg(format!("cannot read secret file {}: {e}", path.display())))?;
        for value in parse_secret_text(&text, state.config.min_secret_len) {
            values.insert(value);
        }
    }
    let mut out: Vec<Vec<u8>> = values.into_iter().collect();
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    Ok(out)
}

fn key_material(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.starts_with("id_")
        || lower.starts_with("credentials")
        || lower.starts_with("secrets")
}

/// Parse `KEY=value`, `KEY: value`, quoted values, `export KEY=value`.
pub fn parse_secret_text(text: &str, min_len: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let split = line.find('=').or_else(|| line.find(':'));
        let Some(pos) = split else { continue };
        let key = line[..pos].trim();
        if key.is_empty() || key.contains(' ') {
            continue;
        }
        let mut value = line[pos + 1..].trim();
        for quote in ['"', '\''] {
            if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
                value = &value[1..value.len() - 1];
                break;
            }
        }
        let value = value.trim();
        if value.len() >= min_len {
            out.push(value.as_bytes().to_vec());
        }
    }
    out
}

/// Stream `reader` to `writer`, replacing each exact secret value. Values must
/// be sorted longest first. Returns the number of replacements.
pub fn redact_stream<R: Read, W: Write>(
    mut reader: R,
    writer: &mut W,
    values: &[Vec<u8>],
) -> io::Result<usize> {
    if values.is_empty() {
        io::copy(&mut reader, writer)?;
        return Ok(0);
    }
    let max_len = values.iter().map(|v| v.len()).max().unwrap_or(0);
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut out: Vec<u8> = Vec::with_capacity(128 * 1024);
    let mut replacements = 0usize;
    let mut eof = false;

    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            eof = true;
        } else {
            buf.extend_from_slice(&chunk[..n]);
        }
        let mut i = 0usize;
        while i < buf.len() {
            if !eof && buf.len() - i < max_len {
                break;
            }
            let mut matched: Option<usize> = None;
            for value in values {
                if buf[i..].starts_with(value) {
                    matched = Some(value.len());
                    break;
                }
            }
            match matched {
                Some(len) => {
                    out.extend_from_slice(MARKER);
                    replacements += 1;
                    i += len;
                }
                None => {
                    out.push(buf[i]);
                    i += 1;
                }
            }
            if out.len() >= 64 * 1024 {
                writer.write_all(&out)?;
                out.clear();
            }
        }
        buf.drain(..i);
        if eof {
            break;
        }
    }
    writer.write_all(&out)?;
    writer.flush()?;
    Ok(replacements)
}

/// Replace secret values in one file. A backup of the original is kept next to
/// it. The rewrite is atomic (temp file + rename).
pub fn scrub_file(state: &State, path: &Path, extra: &[PathBuf]) -> Result<ScrubReport> {
    let meta = fs::metadata(path)
        .map_err(|e| Error::Msg(format!("cannot read {}: {e}", path.display())))?;
    if !meta.is_file() {
        return err(format!("{} is not a regular file", path.display()));
    }
    let _lock = crate::lock::RepoLock::acquire(state)?;
    let values = collect_values(state, extra)?;
    let bytes_in = meta.len();
    if values.is_empty() {
        return Ok(ScrubReport {
            replacements: 0,
            values: 0,
            backup: None,
            bytes_in,
            bytes_out: bytes_in,
        });
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "log".to_string());
    // Keep the backup in the gitignored state folder, not next to the log.
    // A backup beside the log would be picked up by the next snapshot and
    // could be committed with the secret still in it.
    let backup_dir = state.backups_dir().join("scrub");
    fs::create_dir_all(&backup_dir)?;
    let stamp = util::stamp(util::now_unix());
    let mut backup = backup_dir.join(format!("{file_name}-{stamp}"));
    let mut n = 2;
    while backup.exists() {
        backup = backup_dir.join(format!("{file_name}-{stamp}-{n}"));
        n += 1;
    }
    fs::copy(path, &backup)?;

    let tmp = path.with_file_name(format!("{file_name}.vars-tmp-{}", std::process::id()));
    let result = (|| -> Result<usize> {
        let src = fs::File::open(path)?;
        let mut dst = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        let n = redact_stream(src, &mut dst, &values)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(meta.permissions().mode()))?;
        Ok(n)
    })();
    let replacements = match result {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(Error::Io(e));
    }
    let bytes_out = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Ok(ScrubReport {
        replacements,
        values: values.len(),
        backup: Some(backup),
        bytes_in,
        bytes_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[&str]) -> Vec<Vec<u8>> {
        let mut v: Vec<Vec<u8>> = list.iter().map(|s| s.as_bytes().to_vec()).collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.len()));
        v
    }

    fn run(input: &[u8], secrets: &[&str]) -> (Vec<u8>, usize) {
        let mut out = Vec::new();
        let n = redact_stream(input, &mut out, &values(secrets)).unwrap();
        (out, n)
    }

    #[test]
    fn replaces_exact_values_only() {
        let input = b"token=abc123secret and abc123secretx and abc123sec";
        let (out, n) = run(input, &["abc123secret"]);
        assert_eq!(n, 2);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "token=[redacted] and [redacted]x and abc123sec");
    }

    #[test]
    fn longest_value_wins() {
        let (out, n) = run(b"supersecretvalue", &["secret", "supersecretvalue"]);
        assert_eq!(n, 1);
        assert_eq!(String::from_utf8(out).unwrap(), "[redacted]");
    }

    #[test]
    fn works_across_buffer_boundaries() {
        let secret = "abcdefghijklmnop";
        let mut input = vec![b'.'; 64 * 1024 - 5];
        input.extend_from_slice(secret.as_bytes());
        input.extend_from_slice(b"tail");
        let (out, n) = run(&input, &[secret]);
        assert_eq!(n, 1);
        let text = String::from_utf8_lossy(&out);
        assert!(text.ends_with("[redacted]tail"));
        assert_eq!(out.len(), input.len() - secret.len() + MARKER.len());
    }

    #[test]
    fn parses_env_files() {
        let text = "# comment\nTOKEN=abc12345\nQUOTED=\"quoted-value\"\nexport KEY='q'\nSHORT=abc\nURL: postgres://user:pass@host/db\n";
        let found = parse_secret_text(text, 8);
        assert!(found.contains(&b"abc12345".to_vec()));
        assert!(found.contains(&b"quoted-value".to_vec()));
        assert!(found.contains(&b"postgres://user:pass@host/db".to_vec()));
        assert!(!found.iter().any(|v| v == b"abc"));
        assert!(!found.iter().any(|v| v == b"q"));
    }

    #[test]
    fn key_file_body_lines_are_secret_values() {
        let root = std::env::temp_dir().join(format!(
            "vars-scrub-key-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("id_rsa"),
            "-----BEGIN PRIVATE KEY-----\nMIIEabcdefghijklmnop\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let st = State::init(&root).unwrap().0;
        let values = collect_values(&st, &[]).unwrap();
        assert!(values.contains(&b"MIIEabcdefghijklmnop".to_vec()));
        assert!(!values.iter().any(|v| v.starts_with(b"-----BEGIN")));
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn collect_skips_snapshot_dir_and_finds_env() {
        let root = std::env::temp_dir().join(format!(
            "vars-scrub-{}-{}",
            std::process::id(),
            util::now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(".env"), "TOKEN=topsecretvalue").unwrap();
        let st = State::init(&root).unwrap().0;
        fs::write(st.dir.join("copied.env"), "OTHER=notasecretvalue1").unwrap();
        let values = collect_values(&st, &[]).unwrap();
        assert_eq!(values, vec![b"topsecretvalue".to_vec()]);
        fs::remove_dir_all(&root).ok();
    }
}
