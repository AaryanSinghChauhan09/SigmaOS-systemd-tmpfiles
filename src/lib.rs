#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-systemd-tmpfiles: tmpfiles.d(5) parser, store, and apply.
//!
//! Real implementation inspired by systemd-tmpfiles(8): parses tmpfiles.d
//! lines (`type path mode uid gid age argument`), validates them, manages a
//! drop-in file under /etc/tmpfiles.d, and applies changes through the real
//! `systemd-tmpfiles` binary.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// One tmpfiles.d line: `TYPE[flags] PATH MODE UID GID AGE ARG`.
///
/// `ty` keeps the full type token including modifiers (e.g. `L+`, `R!`,
/// `d`, `z`, `f`). Fields after `path` are optional; `-` means unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmpfilesLine {
    /// Type letter plus optional modifier suffixes (`!`, `+`, `-`, `^`).
    pub ty: String,
    /// Absolute path, may contain `%` specifiers (`%t`, `%S`, ...).
    pub path: String,
    /// Octal mode like `0755`, symbolic like `u=rwx`, or `-`.
    pub mode: String,
    /// Owner name/uid or `-`.
    pub user: String,
    /// Group name/gid or `-`.
    pub group: String,
    /// Age expression (`10d`, `1w2d`, `infinity`) or `-`.
    pub age: String,
    /// Type-specific argument (symlink target, content, ...) or `-`.
    pub arg: String,
}

/// tmpfiles.d(5) type letters. Modifier suffixes on the token (`!`, `+`,
/// `-`, `^`) are validated separately.
const TYPE_LETTERS: &str = "vztZTtDdEeFfCcXxRrLlBbSsQqWwHhAaNnIiMm";

fn valid_type_token(ty: &str) -> bool {
    let mut chars = ty.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !TYPE_LETTERS.contains(first) {
        return false;
    }
    // Remaining chars may only be modifier letters.
    chars.all(|c| matches!(c, '!' | '+' | '-' | '^'))
}

/// Age field: `-`, `infinity`, or sequences of `<num><unit>` where unit is
/// s/m/h/d/w/M/y (tmpfiles.d(5) also accepts bare numbers as seconds).
fn valid_age(age: &str) -> bool {
    if age == "-" || age == "infinity" {
        return true;
    }
    let mut rest = age;
    let mut saw = false;
    while !rest.is_empty() {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return false;
        }
        rest = &rest[digits.len()..];
        if let Some(c) = rest.chars().next() {
            if !matches!(c, 's' | 'm' | 'h' | 'd' | 'w' | 'M' | 'y') {
                return false;
            }
            rest = &rest[c.len_utf8()..];
        }
        saw = true;
    }
    saw
}

fn valid_mode(mode: &str) -> bool {
    // Leading ':' or '~' mark conditional-apply modifiers (newer
    // tmpfiles.d); strip before checking the mode body.
    let mode = mode
        .strip_prefix(':')
        .or_else(|| mode.strip_prefix('~'))
        .unwrap_or(mode);
    if mode == "-" {
        return true;
    }
    // Octal (e.g. 0755, 0644) or symbolic (contains rwxugoa+-=stX or starts
    // with a digit).
    if mode.len() <= 4 && mode.chars().all(|c| ('0'..='7').contains(&c)) {
        return true;
    }
    !mode.is_empty()
        && mode
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '=' | ',' | ' '))
}

fn valid_path(p: &str) -> bool {
    // Must be absolute or a % specifier path; tmpfiles.d requires absolute.
    p.starts_with('/') || p.starts_with('%')
}

impl TmpfilesLine {
    /// Render to a tmpfiles.d line. All six fields are always emitted:
    /// `-` placeholders may precede a set argument (e.g. `L /x - - - - /t`).
    pub fn to_line(&self) -> String {
        format!(
            "{} {} {} {} {} {} {}",
            self.ty, self.path, self.mode, self.user, self.group, self.age, self.arg
        )
    }

    /// Basic syntax validation.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_type_token(&self.ty) {
            return Err(format!("invalid type token {:?}", self.ty));
        }
        if !valid_path(&self.path) {
            return Err(format!("path {:?} is not absolute", self.path));
        }
        if !valid_mode(&self.mode) {
            return Err(format!("invalid mode {:?}", self.mode));
        }
        if !valid_age(&self.age) {
            return Err(format!("invalid age {:?}", self.age));
        }
        Ok(())
    }
}

/// Parse tmpfiles.d content. `#` comments and blank lines are skipped.
/// Lines with fewer than two fields are an error.
pub fn parse_conf(text: &str) -> Result<Vec<TmpfilesLine>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let lineno = i + 1;
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.len() < 2 {
            return Err(format!("{lineno}: need at least type and path"));
        }
        let dash = |v: Option<&&str>| -> String {
            match v {
                None | Some(&"-") => "-".to_string(),
                Some(s) => (*s).to_string(),
            }
        };
        let rec = TmpfilesLine {
            ty: toks[0].to_string(),
            path: toks[1].to_string(),
            mode: dash(toks.get(2)),
            user: dash(toks.get(3)),
            group: dash(toks.get(4)),
            age: dash(toks.get(5)),
            arg: dash(toks.get(6)),
        };
        rec.validate().map_err(|e| format!("{lineno}: {e}"))?;
        out.push(rec);
    }
    Ok(out)
}

/// Render lines to tmpfiles.d text with a managed-file header.
pub fn render_conf(lines: &[TmpfilesLine]) -> String {
    let mut out =
        String::from("# SigmaOS tmpfiles drop-in\n# Managed by sigmaos-systemd-tmpfiles.\n");
    for l in lines {
        out.push_str(&l.to_line());
        out.push('\n');
    }
    out
}

/// Managed drop-in file. Env override for tests.
pub fn default_conf_path() -> PathBuf {
    std::env::var("SIGMAOS_TMPFILES_CONF")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/etc/tmpfiles.d/99-sigmaos.conf"))
}

/// systemd-tmpfiles binary path (env override for tests).
pub fn tmpfiles_bin() -> PathBuf {
    std::env::var("SIGMAOS_TMPFILES_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/usr/bin/systemd-tmpfiles"))
}

/// Persistent store for one tmpfiles.d file.
pub struct TmpfilesStore {
    path: PathBuf,
}

impl TmpfilesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn system() -> Self {
        Self::new(default_conf_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> io::Result<String> {
        match fs::read_to_string(&self.path) {
            Ok(s) => Ok(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }

    /// Parse the store file into lines.
    pub fn lines(&self) -> Result<Vec<TmpfilesLine>, String> {
        let text = self.read().map_err(|e| e.to_string())?;
        parse_conf(&text)
    }

    /// Atomically write lines back (temp file + rename, 0644).
    pub fn write_lines(&self, lines: &[TmpfilesLine]) -> Result<(), String> {
        for l in lines {
            l.validate()?;
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let text = render_conf(lines);
        let tmp = self.path.with_extension("conf.tmp");
        fs::write(&tmp, text).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        }
        fs::rename(&tmp, &self.path).map_err(|e| e.to_string())
    }
}

/// Apply the store file via the real `systemd-tmpfiles` binary.
/// `op` is one of `--create`, `--clean`, `--remove`.
pub fn apply(store: &TmpfilesStore, op: &str) -> Result<(), String> {
    let valid = ["--create", "--clean", "--remove", "--cat-config"];
    if !valid.contains(&op) {
        return Err(format!("unsupported operation {op:?}"));
    }
    let out = std::process::Command::new(tmpfiles_bin())
        .arg(op)
        .arg(store.path())
        .output()
        .map_err(|e| format!("cannot run systemd-tmpfiles: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemd-tmpfiles {op} {}: {}",
            store.path().display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Parse every tmpfiles.d file in a directory (sorted by path).
pub fn parse_dir(dir: &Path) -> Result<Vec<(PathBuf, Vec<TmpfilesLine>)>, String> {
    let mut out = Vec::new();
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.to_string()),
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.ends_with(".conf") {
            continue;
        }
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let lines = parse_conf(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push((path, lines));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_realistic_lines() {
        let text = "# comment\n\
                    d /run/mount/utab 0755 root root -\n\
                    L+ /etc/mtab - - - - ../proc/self/mounts\n\
                    f /run/issue 0444 - - - \"SigmaOS\"\n\
                    R! /var/tmp/flatpak-cache-* 0755 - - 1d -\n\
                    z /var/log 0775 root syslog -\n";
        let lines = parse_conf(text).unwrap();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[1].ty, "L+");
        assert_eq!(lines[1].arg, "../proc/self/mounts");
        assert_eq!(lines[3].ty, "R!");
        assert_eq!(lines[3].age, "1d");
        assert_eq!(lines[3].arg, "-");
    }

    #[test]
    fn parse_errors() {
        assert!(parse_conf("d").is_err());
        assert!(parse_conf("? /x").is_err());
        assert!(parse_conf("d relative/path").is_err());
        assert!(parse_conf("d /x bad!mode").is_err());
        assert!(parse_conf("d /x 0755 - - notanage").is_err());
    }

    #[test]
    fn age_forms() {
        for ok in [
            "-", "infinity", "10d", "1w2d", "30s", "2h", "1y", "5M", "90", "1d2",
        ] {
            assert!(valid_age(ok), "{ok}");
        }
        for bad in ["", "d", "1x", "-5d", "1..5d"] {
            assert!(!valid_age(bad), "{bad}");
        }
    }

    #[test]
    fn render_roundtrip() {
        let lines = vec![
            TmpfilesLine {
                ty: "d".into(),
                path: "/run/test".into(),
                mode: "0755".into(),
                user: "root".into(),
                group: "root".into(),
                age: "-".into(),
                arg: "-".into(),
            },
            TmpfilesLine {
                ty: "L+".into(),
                path: "/etc/link".into(),
                mode: "-".into(),
                user: "-".into(),
                group: "-".into(),
                age: "-".into(),
                arg: "../target".into(),
            },
        ];
        let text = render_conf(&lines);
        let parsed = parse_conf(&text).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].to_line(), lines[0].to_line());
        assert_eq!(parsed[1].to_line(), lines[1].to_line());
    }

    #[test]
    fn store_write_and_parse_dir() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "stmpfiles-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("tmpfiles.d")).unwrap();
        let conf = dir.join("tmpfiles.d/99-test.conf");
        let store = TmpfilesStore::new(&conf);
        store
            .write_lines(&[TmpfilesLine {
                ty: "d".into(),
                path: "/run/sigtest".into(),
                mode: "0700".into(),
                user: "-".into(),
                group: "-".into(),
                age: "-".into(),
                arg: "-".into(),
            }])
            .unwrap();
        let files = parse_dir(&dir.join("tmpfiles.d")).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].1.len(), 1);
        assert!(store
            .write_lines(&[TmpfilesLine {
                ty: "d".into(),
                path: "bad".into(),
                mode: "-".into(),
                user: "-".into(),
                group: "-".into(),
                age: "-".into(),
                arg: "-".into(),
            }])
            .is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
