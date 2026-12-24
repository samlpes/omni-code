//! The user's own PATH for an app started from its icon.
//!
//! macOS and Linux desktops start apps with a minimal PATH, without Homebrew,
//! Node or npm's global folder. CLIs would not be found, and scripts such as
//! `#!/usr/bin/env node` could not run.

use std::io::{IsTerminal, Read};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(5);

/// Takes PATH over from the login shell. Must run before any thread starts.
pub fn adopt() {
    if std::io::stdin().is_terminal() {
        return; // started from a terminal, which has set it already
    }
    let default = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };
    let shell = std::env::var("SHELL").unwrap_or_else(|_| default.into());
    if let Some(path) = login_path(&shell, TIMEOUT) {
        // SAFETY: called first thing in `run`, while there is only one thread.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// Asks through `env`, whose output is the same for every kind of shell.
fn login_path(shell: &str, timeout: Duration) -> Option<String> {
    let mut child = Command::new(shell)
        .args(["-ilc", "/usr/bin/env"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let clean = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => break false,
        }
    };
    if !clean {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    // Do not wait for the end of the stream: a program that the shell's
    // startup files left in the background may hold it open.
    let mut out = vec![0; 64 * 1024];
    let n = child.stdout.take()?.read(&mut out).ok()?;
    let out = String::from_utf8_lossy(&out[..n]);
    let path = out.lines().rev().find_map(|l| l.strip_prefix("PATH="))?;
    (!path.is_empty()).then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn shell(name: &str, body: &str) -> String {
        let file = format!("omni-shell-{}-{name}", std::process::id());
        let path = std::env::temp_dir().join(file);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn reads_the_path_among_other_output() {
        let s = shell("ok", "echo Welcome\nPATH=/opt/x:/usr/bin exec /usr/bin/env");
        let path = login_path(&s, Duration::from_secs(20));
        std::fs::remove_file(s).unwrap();
        assert_eq!(path.as_deref(), Some("/opt/x:/usr/bin"));
    }

    #[test]
    fn gives_up_on_a_shell_that_hangs_or_is_missing() {
        let s = shell("hangs", "exec sleep 30");
        let started = Instant::now();
        assert_eq!(login_path(&s, Duration::from_millis(200)), None);
        std::fs::remove_file(s).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(login_path("/no/such/shell", TIMEOUT), None);
    }
}
