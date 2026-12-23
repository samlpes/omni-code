//! Where a path named by an agent lies relative to its working directory.

use omni_core::ApprovalKind;
use std::path::{Path, PathBuf};

/// Folders and files inside a project that configure tools or agents. Writing
/// them can run code or loosen permissions, so they are not ordinary edits.
const PROTECTED: &[&str] = &[
    ".git",
    ".omni",
    ".claude",
    ".codex",
    ".gemini",
    ".kimi",
    ".kimi-code",
    ".mcp.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Project,
    /// In the project, but see [`PROTECTED`].
    Protected,
    Outside,
}

/// The category for writing `path`.
pub fn write_kind(path: &str, cwd: &Path) -> ApprovalKind {
    match scope(path, cwd) {
        Scope::Project => ApprovalKind::WriteInProject,
        Scope::Protected => ApprovalKind::Other,
        Scope::Outside => ApprovalKind::WriteOutside,
    }
}

/// The category for reading `path`: only the project is freely readable.
pub fn read_kind(path: &str, cwd: &Path) -> ApprovalKind {
    match scope(path, cwd) {
        Scope::Outside => ApprovalKind::Other,
        _ => ApprovalKind::Read,
    }
}

/// Classifies `path` (absolute, or relative to `cwd`). Works on the text, so
/// Windows paths are understood on every platform, then follows symlinks
/// where the files exist.
pub fn scope(path: &str, cwd: &Path) -> Scope {
    let cwd_text = cwd.to_string_lossy();
    let root = parts(&cwd_text);
    let full = if is_absolute(path) {
        parts(path)
    } else {
        parts(&format!("{cwd_text}/{path}"))
    };
    // Windows paths ignore case; elsewhere a mismatch just means asking.
    let fold = has_drive(&cwd_text);
    let same = |a: &String, b: &String| a == b || (fold && a.eq_ignore_ascii_case(b));
    let inside = full.len() >= root.len() && root.iter().zip(&full).all(|(a, b)| same(a, b));
    if !inside || escapes(path, cwd) {
        return Scope::Outside;
    }
    let protected = full[root.len()..]
        .iter()
        .any(|c| PROTECTED.iter().any(|p| p.eq_ignore_ascii_case(c)));
    if protected {
        Scope::Protected
    } else {
        Scope::Project
    }
}

fn has_drive(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

fn is_absolute(p: &str) -> bool {
    p.starts_with(['/', '\\']) || has_drive(p)
}

/// Path components with `.` and `..` resolved.
fn parts(p: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in p.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c.to_string()),
        }
    }
    out
}

/// Whether symlinks lead `path` out of `cwd`.
fn escapes(path: &str, cwd: &Path) -> bool {
    let Ok(root) = cwd.canonicalize() else {
        return false; // nothing on disk to follow
    };
    let full: PathBuf = cwd.join(path);
    // A file about to be created has no real path yet; its folder does. A
    // dangling link counts as leaving: writing through it could go anywhere.
    for p in full.ancestors() {
        if let Ok(real) = p.canonicalize() {
            return !real.starts_with(&root);
        }
        if p.symlink_metadata().is_ok() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_text_paths() {
        let s = |p| scope(p, Path::new("/work/proj"));
        for p in ["/work/proj/src/a.rs", "src/a.rs", "/work/proj", "a/../b"] {
            assert_eq!(s(p), Scope::Project, "{p}");
        }
        for p in [
            "/work/proj-evil/a",
            "../x",
            "/work/proj/../x",
            "/etc/passwd",
            "src/../../x",
        ] {
            assert_eq!(s(p), Scope::Outside, "{p}");
        }
        for p in [".git/hooks/pre-commit", "/work/proj/.claude/settings.json"] {
            assert_eq!(s(p), Scope::Protected, "{p}");
        }
        assert_eq!(s(".github/workflows/ci.yml"), Scope::Project);
        // A task's own worktree lies below `.omni`; its files are ordinary.
        let worktree = Path::new("/work/proj/.omni/worktrees/t1");
        assert_eq!(
            scope("/work/proj/.omni/worktrees/t1/a", worktree),
            Scope::Project
        );
        assert_eq!(scope("/work/proj/a", worktree), Scope::Outside);
    }

    #[test]
    fn classifies_windows_paths_everywhere() {
        let cwd = Path::new("C:/work/proj");
        assert_eq!(scope("c:\\Work\\proj\\a.rs", cwd), Scope::Project);
        assert_eq!(scope("C:\\work\\proj-evil\\a.rs", cwd), Scope::Outside);
        assert_eq!(scope("D:\\work\\proj\\a.rs", cwd), Scope::Outside);
    }

    #[cfg(unix)]
    #[test]
    fn follows_symlinks() {
        use std::os::unix::fs::symlink;
        let (project, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let cwd = project.path();
        symlink(outside.path(), cwd.join("link")).unwrap();
        symlink(outside.path().join("missing"), cwd.join("dangling")).unwrap();
        symlink("/", cwd.join("top")).unwrap();
        assert_eq!(scope("link/new.txt", cwd), Scope::Outside);
        assert_eq!(scope("top/new.txt", cwd), Scope::Outside);
        assert_eq!(scope("link/../new.txt", cwd), Scope::Outside);
        assert_eq!(scope("dangling", cwd), Scope::Outside);
        assert_eq!(scope("new/deep/file.txt", cwd), Scope::Project);
    }
}
