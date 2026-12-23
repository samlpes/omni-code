//! Locating and probing CLI executables.

use crate::Detection;
use omni_core::ProviderId;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Finds `name` on PATH, then in `extra_dirs` (relative to the home dir).
/// GUI apps on macOS/Linux often start with a minimal PATH, and on Windows
/// npm-installed CLIs are `.cmd` shims, so both are searched explicitly.
pub fn locate_binary(name: &str, extra_dirs: &[&str]) -> Option<PathBuf> {
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(h) = &home {
        dirs.extend(extra_dirs.iter().map(|d| h.join(d)));
    }
    if cfg!(windows)
        && let Some(appdata) = std::env::var_os("APPDATA")
    {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }
    dirs.iter()
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Resolves a binary: `$env_var`, then [`locate_binary`], then the bare name.
pub(crate) fn resolve(env_var: &str, name: &str, extra_dirs: &[&str]) -> PathBuf {
    std::env::var_os(env_var)
        .map(PathBuf::from)
        .or_else(|| locate_binary(name, extra_dirs))
        .unwrap_or_else(|| PathBuf::from(name))
}

pub(crate) fn command(program: &Path) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash from the GUI app
    cmd
}

/// Runs `<binary> --version` and reports the first version-looking token.
pub async fn detect_binary(provider: ProviderId, binary: &Path) -> Detection {
    let target = binary.display().to_string();
    let mut cmd = command(binary);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let res = tokio::time::timeout(Duration::from_secs(20), cmd.output()).await;
    let (installed, version, error) = match res {
        Err(_) => (false, None, Some("timed out running --version".into())),
        Ok(Err(e)) => (false, None, Some(e.to_string())),
        Ok(Ok(out)) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            (true, parse_version(&text), None)
        }
        Ok(Ok(out)) => (
            false,
            None,
            Some(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        ),
    };
    Detection {
        provider,
        installed,
        signed_in: None,
        version,
        target,
        error,
    }
}

fn parse_version(text: &str) -> Option<String> {
    text.split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .map(String::from)
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_versions() {
        use super::parse_version as p;
        assert_eq!(p("2.1.346 (Claude Code)").as_deref(), Some("2.1.346"));
        assert_eq!(p("codex-cli 0.98.0\n").as_deref(), Some("0.98.0"));
        assert_eq!(p("v1.2").as_deref(), Some("1.2"));
        assert_eq!(p("unknown"), None);
    }
}
