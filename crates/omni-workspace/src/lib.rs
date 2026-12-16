//! Per-task Git worktrees under `.omni/worktrees`, reused across app runs.

use omni_core::TaskId;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Mutex;

const MAX_REVIEW_BYTES: usize = 1024 * 1024;
const MAX_GIT_METADATA_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("cannot run git: {0}")]
    Io(#[from] std::io::Error),
    #[error("git could not prepare the worktree: {0}")]
    Git(String),
    #[error("invalid task worktree: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, WorkspaceError>;

#[derive(Debug)]
pub struct PreparedWorktree {
    pub path: PathBuf,
    /// Present only when this call created the worktree.
    pub base_commit: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct WorkspaceReview {
    pub branch: String,
    pub base_commit: String,
    pub patch: String,
    pub truncated: bool,
}

#[derive(Default)]
pub struct Workspace {
    preparing: Mutex<()>,
}

impl Workspace {
    /// Creates or validates the dedicated worktree for one task.
    pub async fn prepare(&self, repo: &Path, task_id: TaskId) -> Result<PreparedWorktree> {
        let _preparing = self.preparing.lock().await;
        let repo = std::fs::canonicalize(repo)?;
        let base_commit = git(&repo, ["rev-parse", "--verify", "HEAD"])
            .await?
            .trim()
            .to_owned();
        exclude_omni_dir(&repo).await?;

        let omni = repo.join(".omni");
        let worktrees = omni.join("worktrees");
        ensure_real_dir(&omni)?;
        ensure_real_dir(&worktrees)?;
        let path = worktrees.join(task_id.to_string());
        let branch = format!("omni/{task_id}");

        if path.symlink_metadata().is_ok() {
            return validate(&path, &branch).await.map(|path| PreparedWorktree {
                path,
                base_commit: None,
            });
        }
        git(
            &repo,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("--no-track"),
                OsStr::new("-b"),
                OsStr::new(&branch),
                path.as_os_str(),
                OsStr::new("HEAD"),
            ],
        )
        .await?;
        Ok(PreparedWorktree {
            path,
            base_commit: Some(base_commit),
        })
    }

    /// Returns all task changes without modifying the worktree or its index.
    pub async fn review(
        &self,
        repo: &Path,
        task_id: TaskId,
        base_commit: &str,
    ) -> Result<WorkspaceReview> {
        let _preparing = self.preparing.lock().await;
        let repo = std::fs::canonicalize(repo)?;
        let branch = format!("omni/{task_id}");
        let path = repo
            .join(".omni")
            .join("worktrees")
            .join(task_id.to_string());
        let path = validate(&path, &branch).await?;
        let base = format!("{base_commit}^{{commit}}");
        let base_commit = git(&path, ["rev-parse", "--verify", &base])
            .await?
            .trim()
            .to_owned();
        let ancestor = git_output(
            &path,
            [
                OsStr::new("merge-base"),
                OsStr::new("--is-ancestor"),
                OsStr::new(&base_commit),
                OsStr::new("HEAD"),
            ],
            1024,
        )
        .await?;
        if ancestor.status.code() == Some(1) {
            return Err(WorkspaceError::Invalid(format!(
                "base {base_commit} is not an ancestor of {branch}"
            )));
        }
        check_git_status(&ancestor, false)?;

        let mut patch = Vec::new();
        let tracked = git_output(
            &path,
            [
                OsStr::new("diff"),
                OsStr::new("--no-color"),
                OsStr::new("--no-ext-diff"),
                OsStr::new("--no-textconv"),
                OsStr::new(&base_commit),
                OsStr::new("--"),
            ],
            MAX_REVIEW_BYTES,
        )
        .await?;
        let mut truncated = tracked.truncated;
        if !truncated {
            check_git_status(&tracked, false)?;
        }
        patch.extend_from_slice(&tracked.stdout);

        if !truncated {
            let untracked = git_output(
                &path,
                ["ls-files", "--others", "--exclude-standard", "-z", "--"],
                MAX_GIT_METADATA_BYTES,
            )
            .await?;
            if untracked.truncated {
                truncated = true;
            } else {
                check_git_status(&untracked, false)?;
                for name in untracked
                    .stdout
                    .split(|&b| b == 0)
                    .filter(|p| !p.is_empty())
                {
                    let name = std::str::from_utf8(name).map_err(|_| {
                        WorkspaceError::Invalid("an untracked path is not valid UTF-8".into())
                    })?;
                    let remaining = MAX_REVIEW_BYTES - patch.len();
                    if remaining == 0 {
                        truncated = true;
                        break;
                    }
                    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
                    let addition = git_output(
                        &path,
                        [
                            OsStr::new("diff"),
                            OsStr::new("--no-index"),
                            OsStr::new("--no-color"),
                            OsStr::new("--no-ext-diff"),
                            OsStr::new("--no-textconv"),
                            OsStr::new("--"),
                            OsStr::new(null),
                            OsStr::new(name),
                        ],
                        remaining,
                    )
                    .await?;
                    if addition.truncated {
                        truncated = true;
                    } else {
                        check_git_status(&addition, true)?;
                    }
                    patch.extend_from_slice(&addition.stdout);
                    if truncated {
                        break;
                    }
                }
            }
        }

        Ok(WorkspaceReview {
            branch,
            base_commit,
            patch: String::from_utf8_lossy(&patch).into_owned(),
            truncated,
        })
    }
}

/// Keeps `.omni/` out of the main checkout's `git status`; otherwise a
/// `git add -A` there stages each task worktree as an embedded repository.
/// Uses the repository-local exclude file so no tracked file is modified.
async fn exclude_omni_dir(repo: &Path) -> Result<()> {
    const ENTRY: &str = "/.omni/";
    let exclude = git(repo, ["rev-parse", "--git-path", "info/exclude"]).await?;
    let exclude = repo.join(exclude.trim());
    let current = match std::fs::read_to_string(&exclude) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if current.lines().any(|l| l.trim() == ENTRY) {
        return Ok(());
    }
    if let Some(dir) = exclude.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sep = if current.is_empty() || current.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::write(&exclude, format!("{current}{sep}{ENTRY}\n"))?;
    Ok(())
}

fn ensure_real_dir(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(WorkspaceError::Invalid(format!(
            "{} exists but is not a regular directory",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir(path)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

async fn validate(path: &Path, branch: &str) -> Result<PathBuf> {
    if !path.symlink_metadata()?.file_type().is_dir() {
        return Err(WorkspaceError::Invalid(format!(
            "{} exists but is not a regular directory",
            path.display()
        )));
    }
    let top = git(path, ["rev-parse", "--show-toplevel"]).await?;
    let actual = std::fs::canonicalize(top.trim())?;
    let expected = std::fs::canonicalize(path)?;
    if actual != expected {
        return Err(WorkspaceError::Invalid(format!(
            "{} belongs to a different checkout",
            path.display()
        )));
    }
    let actual_branch = git(path, ["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
    if actual_branch.trim() != branch {
        return Err(WorkspaceError::Invalid(format!(
            "{} is on branch {}, expected {branch}",
            path.display(),
            actual_branch.trim()
        )));
    }
    Ok(expected)
}

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    truncated: bool,
}

async fn git<I, S>(cwd: &Path, args: I) -> Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = git_output(cwd, args, MAX_GIT_METADATA_BYTES).await?;
    if output.truncated {
        return Err(WorkspaceError::Git(
            "command output exceeded its metadata limit".into(),
        ));
    }
    check_git_status(&output, false)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn check_git_status(output: &GitOutput, differences: bool) -> Result<()> {
    if output.status.success() || (differences && output.status.code() == Some(1)) {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    Err(WorkspaceError::Git(if detail.is_empty() {
        output.status.to_string()
    } else {
        detail.into()
    }))
}

async fn git_output<I, S>(cwd: &Path, args: I, limit: usize) -> Result<GitOutput>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut child = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (stdout, stderr) = tokio::join!(read_capped(stdout, limit), read_capped(stderr, 4096));
    let (mut stdout, stdout_truncated) = stdout?;
    let (stderr, stderr_truncated) = stderr?;
    if stdout_truncated || stderr_truncated {
        child.start_kill()?;
    }
    let status = child.wait().await?;
    if stdout_truncated {
        stdout.truncate(limit);
    }
    Ok(GitOutput {
        status,
        stdout,
        stderr,
        truncated: stdout_truncated,
    })
}

async fn read_capped(
    reader: impl AsyncRead + Unpin,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    let truncated = bytes.len() > limit;
    Ok((bytes, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn git_test(repo: &Path, args: &[&str]) {
        let status = StdCommand::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_test(dir.path(), &["init", "--quiet"]);
        git_test(dir.path(), &["config", "user.name", "Omni Test"]);
        git_test(
            dir.path(),
            &["config", "user.email", "omni@example.invalid"],
        );
        std::fs::write(dir.path().join("note.txt"), "committed\n").unwrap();
        git_test(dir.path(), &["add", "note.txt"]);
        git_test(dir.path(), &["commit", "--quiet", "-m", "initial"]);
        dir
    }

    #[tokio::test]
    async fn creates_reuses_and_preserves_task_worktree() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let (first, second) = tokio::join!(
            workspace.prepare(repo.path(), task),
            workspace.prepare(repo.path(), task)
        );
        let prepared = first.unwrap();
        let base_commit = prepared.base_commit.clone().unwrap();
        assert_eq!(
            git(repo.path(), ["rev-parse", "HEAD"])
                .await
                .unwrap()
                .trim(),
            base_commit
        );
        let path = prepared.path;
        let reused = second.unwrap();
        assert_eq!(reused.path, path);
        assert_eq!(reused.base_commit, None);
        assert!(path.ends_with(format!(".omni/worktrees/{task}")));
        assert_eq!(
            std::fs::read_to_string(path.join("note.txt")).unwrap(),
            "committed\n"
        );
        assert_eq!(
            git(&path, ["symbolic-ref", "--short", "HEAD"])
                .await
                .unwrap()
                .trim(),
            format!("omni/{task}")
        );

        std::fs::write(path.join("local.txt"), "keep me\n").unwrap();
        assert_eq!(
            workspace.prepare(repo.path(), task).await.unwrap().path,
            path
        );
        assert_eq!(
            std::fs::read_to_string(path.join("local.txt")).unwrap(),
            "keep me\n"
        );

        // The main checkout must not see `.omni/` as untracked, and repeated
        // preparation must not duplicate the exclude entry.
        let status = git(repo.path(), ["status", "--porcelain"]).await.unwrap();
        assert!(status.is_empty(), "main checkout is dirty: {status}");
        let exclude = std::fs::read_to_string(repo.path().join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches("/.omni/").count(), 1);
    }

    #[tokio::test]
    async fn review_includes_committed_staged_unstaged_and_new_files() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        let path = prepared.path;
        let clean = workspace.review(repo.path(), task, &base).await.unwrap();
        assert!(clean.patch.is_empty());
        assert!(!clean.truncated);

        std::fs::write(path.join("committed.txt"), "committed edit\n").unwrap();
        git_test(&path, &["add", "committed.txt"]);
        git_test(&path, &["commit", "--quiet", "-m", "agent commit"]);
        std::fs::write(path.join("staged.txt"), "staged edit\n").unwrap();
        git_test(&path, &["add", "staged.txt"]);
        std::fs::write(path.join("note.txt"), "unstaged edit\n").unwrap();
        std::fs::write(path.join("new file.txt"), "new file edit\n").unwrap();

        let review = workspace.review(repo.path(), task, &base).await.unwrap();
        assert_eq!(review.branch, format!("omni/{task}"));
        assert_eq!(review.base_commit, base);
        for expected in [
            "+committed edit",
            "+staged edit",
            "+unstaged edit",
            "+new file edit",
        ] {
            assert!(review.patch.contains(expected), "missing {expected:?}");
        }
        assert!(!review.truncated);
    }

    #[tokio::test]
    async fn review_rejects_an_invalid_base_and_caps_large_patches() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        assert!(
            workspace
                .review(repo.path(), task, "not-a-commit")
                .await
                .is_err()
        );

        std::fs::write(
            prepared.path.join("note.txt"),
            "x".repeat(MAX_REVIEW_BYTES * 2),
        )
        .unwrap();
        let review = workspace.review(repo.path(), task, &base).await.unwrap();
        assert!(review.truncated);
        assert!(review.patch.len() <= MAX_REVIEW_BYTES);
    }

    #[tokio::test]
    async fn rejects_a_non_repository_before_creating_directories() {
        let dir = tempfile::tempdir().unwrap();
        let error = Workspace::default()
            .prepare(dir.path(), TaskId::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("git could not prepare"));
        assert!(!dir.path().join(".omni").exists());
    }

    #[tokio::test]
    async fn rejects_an_unrelated_existing_directory_without_deleting_it() {
        let repo = repository();
        let task = TaskId::new();
        let path = repo
            .path()
            .join(".omni")
            .join("worktrees")
            .join(task.to_string());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("keep.txt"), "untouched\n").unwrap();

        let error = Workspace::default()
            .prepare(repo.path(), task)
            .await
            .unwrap_err();
        assert!(matches!(error, WorkspaceError::Invalid(_)));
        assert_eq!(
            std::fs::read_to_string(path.join("keep.txt")).unwrap(),
            "untouched\n"
        );
    }
}
