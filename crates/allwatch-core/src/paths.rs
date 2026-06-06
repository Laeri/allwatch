//! Platform directories and path expansion.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;

/// Platform project dirs for allwatch (`ch.devedis.allwatch`).
pub fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("ch", "devedis", "allwatch")
        .context("could not determine platform directories")
}

/// Default config file path (`<config_dir>/config.toml`).
pub fn config_path() -> Result<PathBuf> {
    Ok(project_dirs()?.config_dir().join("config.toml"))
}

/// Default SQLite store path (`<data_dir>/history.db`).
pub fn default_db_path() -> Result<PathBuf> {
    Ok(project_dirs()?.data_dir().join("history.db"))
}

/// Directory for daemon log files.
pub fn log_dir() -> Result<PathBuf> {
    Ok(project_dirs()?.data_dir().join("logs"))
}

/// Directory for runtime state (pidfile, sockets). Falls back to the cache dir
/// on platforms without a dedicated runtime dir.
pub fn runtime_dir() -> Result<PathBuf> {
    let dirs = project_dirs()?;
    Ok(dirs
        .runtime_dir()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dirs.cache_dir().to_path_buf()))
}

/// Path to the daemon pidfile.
pub fn pid_path() -> Result<PathBuf> {
    Ok(runtime_dir()?.join("daemon.pid"))
}

/// Expand a leading `~` and `$VAR` / `${VAR}` references in a path string.
pub fn expand(input: &str) -> PathBuf {
    let expanded = expand_env(input);
    if expanded == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from(expanded));
    }
    if let Some(rest) = expanded.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(expanded)
}

/// The user's home directory, if determinable.
pub fn home_dir() -> Option<PathBuf> {
    directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
}

/// Replace `$VAR` and `${VAR}` with environment values (unknown vars left as-is).
///
/// Literal (non-`$`) text is copied as UTF-8 `&str` slices, so multi-byte paths
/// such as `~/café` survive intact. The `$`, `{`, `}`, and variable-name bytes
/// are all ASCII, so every slice boundary lands on a char boundary.
fn expand_env(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut literal_start = 0;

    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        // Flush the literal run preceding this '$'.
        out.push_str(&input[literal_start..i]);

        if bytes.get(i + 1) == Some(&b'{') {
            // ${VAR}
            match input[i + 2..].find('}') {
                Some(rel) => {
                    push_var(&mut out, &input[i + 2..i + 2 + rel]);
                    i = i + 2 + rel + 1;
                }
                None => {
                    out.push('$');
                    i += 1;
                }
            }
        } else {
            // $VAR — letters, digits, underscore
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end == start {
                out.push('$'); // bare '$'
                i += 1;
            } else {
                push_var(&mut out, &input[start..end]);
                i = end;
            }
        }
        literal_start = i;
    }
    out.push_str(&input[literal_start..]);
    out
}

/// Append the value of `name` (or `$name` if unset) to `out`.
fn push_var(out: &mut String, name: &str) {
    match std::env::var(name) {
        Ok(val) => out.push_str(&val),
        Err(_) => {
            out.push('$');
            out.push_str(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_env_vars() {
        // SAFETY: single-threaded test setup.
        unsafe { std::env::set_var("ALLWATCH_TEST_VAR", "/tmp/aw") };
        assert_eq!(expand_env("$ALLWATCH_TEST_VAR/x"), "/tmp/aw/x");
        assert_eq!(expand_env("${ALLWATCH_TEST_VAR}/y"), "/tmp/aw/y");
        assert_eq!(expand_env("no/vars/here"), "no/vars/here");
    }

    #[test]
    fn unknown_var_left_intact() {
        assert_eq!(
            expand_env("$DEFINITELY_NOT_SET_123"),
            "$DEFINITELY_NOT_SET_123"
        );
    }

    #[test]
    fn preserves_non_ascii_paths() {
        // Multi-byte UTF-8 must survive verbatim.
        assert_eq!(
            expand_env("/Users/José/café/файл.txt"),
            "/Users/José/café/файл.txt"
        );
        // SAFETY: single-threaded test setup.
        unsafe { std::env::set_var("ALLWATCH_NONASCII", "/tmp/José") };
        assert_eq!(expand_env("$ALLWATCH_NONASCII/café"), "/tmp/José/café");
    }
}
