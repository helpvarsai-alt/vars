//! Local config in `.vars/config.v1`. Plain `key=value` lines, no parser deps.

use std::fs;
use std::path::Path;

use crate::glob;
use crate::{Error, Result};

pub const FILE_NAME: &str = "config.v1";

#[derive(Clone, Debug)]
pub struct Config {
    /// Files larger than this are skipped, never copied.
    pub max_file_bytes: u64,
    /// Warn and prune oldest first above this total.
    pub warn_total_bytes: u64,
    /// Seconds between automatic checkpoint snapshots during a watch.
    pub checkpoint_secs: u64,
    /// Secret values shorter than this are ignored by `scrub`.
    pub min_secret_len: usize,
    /// Build output and other paths never snapshotted.
    pub ignore: Vec<String>,
    /// Patterns whose files never enter a snapshot.
    pub secrets: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_file_bytes: 100 * 1024 * 1024,
            warn_total_bytes: 2 * 1024 * 1024 * 1024,
            checkpoint_secs: 120,
            min_secret_len: 8,
            ignore: [
                ".git",
                ".vars",
                "node_modules",
                "target",
                "dist",
                "build",
                "out",
                ".venv",
                "venv",
                "__pycache__",
                ".mypy_cache",
                ".pytest_cache",
                ".ruff_cache",
                ".next",
                ".turbo",
                ".cache",
                "coverage",
                ".idea",
                ".DS_Store",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            secrets: [
                ".env",
                ".env.*",
                "*.pem",
                "*.key",
                "id_rsa*",
                "id_ed25519*",
                "id_ecdsa*",
                "credentials*",
                "*credentials*",
                "secrets*",
                "*.p12",
                "*.pfx",
                ".npmrc",
                ".netrc",
                ".pgpass",
                "*.keystore",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

impl Config {
    pub fn load(state_dir: &Path) -> Result<Config> {
        let path = state_dir.join(FILE_NAME);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(Error::Io(e)),
        };
        Ok(Config::parse(&text))
    }

    pub fn parse(text: &str) -> Config {
        let mut cfg = Config::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "max_file_bytes" => {
                    if let Ok(v) = value.parse() {
                        cfg.max_file_bytes = v;
                    }
                }
                "warn_total_bytes" => {
                    if let Ok(v) = value.parse() {
                        cfg.warn_total_bytes = v;
                    }
                }
                "checkpoint_secs" => {
                    if let Ok(v) = value.parse() {
                        cfg.checkpoint_secs = v;
                    }
                }
                "min_secret_len" => {
                    if let Ok(v) = value.parse() {
                        cfg.min_secret_len = v;
                    }
                }
                "ignore" => cfg.ignore = split_list(value),
                "secrets" => cfg.secrets = split_list(value),
                _ => {}
            }
        }
        cfg
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("# vars config. Edit and save; vars reads it on every command.\n");
        out.push_str(&format!("max_file_bytes={}\n", self.max_file_bytes));
        out.push_str(&format!("warn_total_bytes={}\n", self.warn_total_bytes));
        out.push_str(&format!("checkpoint_secs={}\n", self.checkpoint_secs));
        out.push_str(&format!("min_secret_len={}\n", self.min_secret_len));
        out.push_str(&format!("ignore={}\n", self.ignore.join(",")));
        out.push_str(&format!("secrets={}\n", self.secrets.join(",")));
        out
    }

    pub fn is_ignored(&self, rel: &str, name: &str) -> bool {
        glob::matches(&self.ignore, rel, name)
    }

    pub fn is_secret(&self, rel: &str, name: &str) -> bool {
        glob::matches(&self.secrets, rel, name)
    }
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_required_secret_list() {
        let cfg = Config::default();
        for name in [
            ".env",
            ".env.production",
            "server.pem",
            "server.key",
            "id_rsa",
            "id_rsa.pub",
            "credentials.json",
            "my_credentials.txt",
        ] {
            assert!(cfg.is_secret(name, name), "{name} must be secret");
        }
        assert!(!cfg.is_secret("main.rs", "main.rs"));
        assert!(!cfg.is_secret(".env.example", "app.env.example"));
    }

    #[test]
    fn parse_and_render_roundtrip() {
        let cfg = Config {
            ignore: vec!["target".into(), "dist".into()],
            max_file_bytes: 42,
            ..Config::default()
        };
        let back = Config::parse(&cfg.render());
        assert_eq!(back.max_file_bytes, 42);
        assert_eq!(back.ignore, cfg.ignore);
        assert_eq!(back.secrets, cfg.secrets);
    }
}
