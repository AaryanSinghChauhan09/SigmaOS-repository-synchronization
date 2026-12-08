#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-repository-synchronization: package-repository mirror sync.
//!
//! Real implementation over `rsync`: named mirrors of package pools
//! (deb mirror trees, Arch repo dirs) with `--delete`/`--times`/
//! `--compress` semantics, dry-run verification via `-n
//! --itemize-changes`, and a TSV config store under XDG config.
//!
//! Binary is `SIGMAOS_RSYNC` or `rsync`.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// One configured mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirror {
    /// Mirror name (unique).
    pub name: String,
    /// Source: `rsync://host/path`, `host:path` (ssh), or local path.
    pub source: String,
    /// Local destination directory.
    pub dest: String,
    /// rsync option tokens (`delete`, `times`, `compress`, `perms`,
    /// `links`, `update`, `checksum`) plus `exclude:PATTERN` entries.
    pub opts: Vec<String>,
}

impl Mirror {
    /// Serialize to the TSV store line.
    pub fn to_line(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            self.name,
            self.source,
            self.dest,
            self.opts.join(",")
        )
    }

    /// Parse one TSV line. Returns `None` for comments/blank lines.
    pub fn parse_line(line: &str) -> Option<Result<Self, String>> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 {
            return Some(Err(format!("bad mirror line: {line:?}")));
        }
        let opts = if f.len() > 3 && !f[3].trim().is_empty() {
            f[3].split(',').map(|s| s.trim().to_string()).collect()
        } else {
            Vec::new()
        };
        Some(Ok(Self {
            name: f[0].to_string(),
            source: f[1].to_string(),
            dest: f[2].to_string(),
            opts,
        }))
    }
}

/// Default config path: `$SIGMAOS_MIRROR_CONF`, else
/// `$XDG_CONFIG_HOME/sigmaos/repo-mirrors.conf`, else
/// `~/.config/sigmaos/repo-mirrors.conf`.
pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("SIGMAOS_MIRROR_CONF") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("sigmaos").join("repo-mirrors.conf")
}

/// Load all mirrors from the config file (missing file = empty list).
pub fn load_mirrors() -> io::Result<Vec<Mirror>> {
    let path = config_path();
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut mirrors = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if let Some(parsed) = Mirror::parse_line(line) {
            match parsed {
                Ok(m) => mirrors.push(m),
                Err(e) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}:{}: {e}", path.display(), n + 1),
                    ));
                }
            }
        }
    }
    Ok(mirrors)
}

/// Persist mirrors atomically (write temp + rename).
pub fn save_mirrors(mirrors: &[Mirror]) -> io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut text = String::from("# sigmaos repo mirrors — name<TAB>source<TAB>dest<TAB>opts\n");
    for m in mirrors {
        text.push_str(&m.to_line());
        text.push('\n');
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)
}

/// Add or replace a mirror by name.
pub fn upsert_mirror(m: Mirror) -> io::Result<()> {
    let mut mirrors = load_mirrors()?;
    if let Some(existing) = mirrors.iter_mut().find(|x| x.name == m.name) {
        *existing = m;
    } else {
        mirrors.push(m);
    }
    save_mirrors(&mirrors)
}

/// Remove a mirror by name; `Ok(false)` when absent.
pub fn remove_mirror(name: &str) -> io::Result<bool> {
    let mut mirrors = load_mirrors()?;
    let before = mirrors.len();
    mirrors.retain(|m| m.name != name);
    if mirrors.len() == before {
        return Ok(false);
    }
    save_mirrors(&mirrors)?;
    Ok(true)
}

fn rsync_bin() -> String {
    std::env::var("SIGMAOS_RSYNC")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "rsync".to_string())
}

/// Map option tokens to rsync flags.
fn rsync_args(m: &Mirror, dry_run: bool) -> Vec<String> {
    let mut args = vec![
        "-rt".to_string(), // recursive + times by default
        "--stats".to_string(),
    ];
    if dry_run {
        args.push("-n".to_string());
        args.push("--itemize-changes".to_string());
    }
    for opt in &m.opts {
        match opt.as_str() {
            "delete" => args.push("--delete".to_string()),
            "compress" | "z" => args.push("-z".to_string()),
            "perms" => args.push("-p".to_string()),
            "links" => args.push("-l".to_string()),
            "update" => args.push("-u".to_string()),
            "checksum" => args.push("-c".to_string()),
            "verbose" | "v" => args.push("-v".to_string()),
            s if s.starts_with("exclude:") => {
                args.push("--exclude".to_string());
                args.push(s[8..].to_string());
            }
            s if s.starts_with("include:") => {
                args.push("--include".to_string());
                args.push(s[8..].to_string());
            }
            _ => {}
        }
    }
    args.push(format!("{}/", m.source.trim_end_matches('/')));
    args.push(format!("{}/", m.dest.trim_end_matches('/')));
    args
}

/// Run one mirror sync (or dry-run when `dry_run`). Returns rsync's
/// combined output.
pub fn sync(m: &Mirror, dry_run: bool) -> io::Result<String> {
    let args = rsync_args(m, dry_run);
    let out = Command::new(rsync_bin())
        .args(&args)
        .stdin(Stdio::null())
        .output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(io::Error::other(format!(
            "rsync failed ({}): {}",
            out.status,
            text.trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_line_roundtrip() {
        let m = Mirror {
            name: "debian".into(),
            source: "rsync://ftp.debian.org/debian".into(),
            dest: "/srv/mirror/debian".into(),
            opts: vec!["delete".into(), "compress".into(), "exclude:*.tmp".into()],
        };
        let parsed = Mirror::parse_line(&m.to_line()).unwrap().unwrap();
        assert_eq!(parsed, m);
        assert!(Mirror::parse_line("# comment").is_none());
        assert!(Mirror::parse_line("bad line").unwrap().is_err());
    }

    #[test]
    fn config_store_roundtrip() {
        let dir = std::env::temp_dir().join(format!("sigmir-{}", std::process::id()));
        std::env::set_var("SIGMAOS_MIRROR_CONF", dir.join("mirrors.conf"));
        upsert_mirror(Mirror {
            name: "a".into(),
            source: "src/a".into(),
            dest: "dst/a".into(),
            opts: vec!["delete".into()],
        })
        .unwrap();
        upsert_mirror(Mirror {
            name: "b".into(),
            source: "src/b".into(),
            dest: "dst/b".into(),
            opts: vec![],
        })
        .unwrap();
        // upsert replaces
        upsert_mirror(Mirror {
            name: "a".into(),
            source: "src/a2".into(),
            dest: "dst/a".into(),
            opts: vec![],
        })
        .unwrap();
        let mirrors = load_mirrors().unwrap();
        assert_eq!(mirrors.len(), 2);
        assert_eq!(mirrors[0].source, "src/a2");
        assert!(remove_mirror("b").unwrap());
        assert!(!remove_mirror("b").unwrap());
        std::env::remove_var("SIGMAOS_MIRROR_CONF");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rsync_args_shape() {
        let m = Mirror {
            name: "x".into(),
            source: "host:/pool".into(),
            dest: "/srv/pool".into(),
            opts: vec!["delete".into(), "compress".into(), "exclude:*.tmp".into()],
        };
        let args = rsync_args(&m, true);
        let joined = args.join(" ");
        assert!(joined.contains("--delete"));
        assert!(joined.contains("-z"));
        assert!(joined.contains("-n"));
        assert!(joined.contains("--itemize-changes"));
        assert!(joined.contains("host:/pool/"));
        assert!(joined.contains("/srv/pool/"));
    }

    #[test]
    fn sync_local_dry_run() {
        let dir = std::env::temp_dir().join(format!("sigsync-{}", std::process::id()));
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        fs::write(src.join("Packages.gz"), b"data").unwrap();
        let m = Mirror {
            name: "local".into(),
            source: src.display().to_string(),
            dest: dst.display().to_string(),
            opts: vec!["delete".into()],
        };
        // Dry run reports the new file without writing it.
        let out = sync(&m, true).unwrap();
        assert!(out.contains("Packages.gz") || out.contains("file list"));
        assert!(!dst.join("Packages.gz").exists());
        // Real sync writes it.
        sync(&m, false).unwrap();
        assert!(dst.join("Packages.gz").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
