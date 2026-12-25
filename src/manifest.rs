//! Snapshot manifest. Line based text so the crate needs no JSON or YAML.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::util;
use crate::{err, Error, Result};

pub const MANIFEST_NAME: &str = "manifest.v1";
const HEADER: &str = "vars-snapshot 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub rel: Vec<u8>,
    pub sha256: String,
    pub size: u64,
    pub mode: u32,
    /// Modification time in seconds since the Unix epoch, when known.
    pub mtime: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub rel: Vec<u8>,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub id: String,
    pub reason: String,
    pub created: u64,
    pub root: Vec<u8>,
    pub files: u64,
    pub bytes: u64,
    pub entries: Vec<Entry>,
    pub skipped: Vec<Skipped>,
}

pub fn path_str(rel: &[u8]) -> String {
    String::from_utf8_lossy(rel).to_string()
}

impl Manifest {
    pub fn new(id: &str, reason: &str, created: u64, root: &Path) -> Manifest {
        Manifest {
            id: id.to_string(),
            reason: reason.to_string(),
            created,
            root: root.as_os_str().as_bytes().to_vec(),
            files: 0,
            bytes: 0,
            entries: Vec::new(),
            skipped: Vec::new(),
        }
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(HEADER);
        out.push('\n');
        out.push_str(&format!("id\t{}\n", self.id));
        out.push_str(&format!("reason\t{}\n", self.reason));
        out.push_str(&format!("created\t{}\n", self.created));
        out.push_str(&format!("root\t{}\n", util::escape(&self.root)));
        out.push_str(&format!("files\t{}\n", self.files));
        out.push_str(&format!("bytes\t{}\n", self.bytes));
        for e in &self.entries {
            out.push_str(&format!(
                "f\t{}\t{}\t{:o}\t{}\t{}\n",
                e.sha256,
                e.size,
                e.mode,
                util::escape(&e.rel),
                e.mtime
            ));
        }
        for s in &self.skipped {
            out.push_str(&format!(
                "s\t{}\t{}\n",
                util::escape(s.reason.as_bytes()),
                util::escape(&s.rel)
            ));
        }
        out
    }

    pub fn parse(text: &str) -> Result<Manifest> {
        let mut lines = text.lines();
        match lines.next() {
            Some(HEADER) => {}
            _ => return err("manifest: bad header"),
        }
        let mut m = Manifest {
            id: String::new(),
            reason: String::new(),
            created: 0,
            root: Vec::new(),
            files: 0,
            bytes: 0,
            entries: Vec::new(),
            skipped: Vec::new(),
        };
        for line in lines {
            let mut parts = line.split('\t');
            let Some(kind) = parts.next() else { continue };
            match kind {
                "id" => m.id = parts.next().unwrap_or_default().to_string(),
                "reason" => m.reason = parts.next().unwrap_or_default().to_string(),
                "created" => {
                    m.created = parts.next().unwrap_or("0").parse().unwrap_or(0);
                }
                "root" => m.root = util::unescape(parts.next().unwrap_or_default()),
                "files" => m.files = parts.next().unwrap_or("0").parse().unwrap_or(0),
                "bytes" => m.bytes = parts.next().unwrap_or("0").parse().unwrap_or(0),
                "f" => {
                    let sha = parts.next().unwrap_or_default().to_string();
                    let size = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    let mode =
                        u32::from_str_radix(parts.next().unwrap_or("644"), 8).unwrap_or(0o644);
                    let rel = util::unescape(parts.next().unwrap_or_default());
                    let mtime = parts.next().unwrap_or("0").parse().unwrap_or(0);
                    m.entries.push(Entry {
                        rel,
                        sha256: sha,
                        size,
                        mode,
                        mtime,
                    });
                }
                "s" => {
                    let skip_reason = util::unescape(parts.next().unwrap_or_default());
                    let rel = util::unescape(parts.next().unwrap_or_default());
                    m.skipped.push(Skipped {
                        rel,
                        reason: String::from_utf8_lossy(&skip_reason).to_string(),
                    });
                }
                _ => {}
            }
        }
        if m.id.is_empty() {
            return err("manifest: no id");
        }
        Ok(m)
    }

    pub fn write(&self, dir: &Path) -> Result<()> {
        fs::write(dir.join(MANIFEST_NAME), self.render()).map_err(Error::Io)
    }

    pub fn load(dir: &Path) -> Result<Manifest> {
        let text = fs::read_to_string(dir.join(MANIFEST_NAME))
            .map_err(|e| Error::Msg(format!("cannot read manifest in {}: {e}", dir.display())))?;
        Manifest::parse(&text)
    }

    pub fn find(&self, rel: &[u8]) -> Option<&Entry> {
        self.entries.iter().find(|e| e.rel == rel)
    }
}

pub fn blob_path(snapshot_dir: &Path, rel: &[u8]) -> std::path::PathBuf {
    snapshot_dir
        .join("files")
        .join(crate::util::bytes_to_path(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_parse_roundtrip() {
        let mut m = Manifest::new(
            "20260101T000000Z-x",
            "watch-start",
            100,
            Path::new("/tmp/r"),
        );
        m.files = 1;
        m.bytes = 3;
        m.entries.push(Entry {
            rel: b"a\tb.txt".to_vec(),
            sha256: "ab".to_string(),
            size: 3,
            mode: 0o600,
            mtime: 0,
        });
        m.skipped.push(Skipped {
            rel: b".env".to_vec(),
            reason: "secret".to_string(),
        });
        let back = Manifest::parse(&m.render()).unwrap();
        assert_eq!(back.id, m.id);
        assert_eq!(back.entries, m.entries);
        assert_eq!(back.skipped, m.skipped);
        assert_eq!(back.root, m.root);
    }
}
