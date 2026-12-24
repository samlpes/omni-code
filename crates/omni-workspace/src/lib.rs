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
    #[error("git reported a problem: {0}")]
    Git(String),
    #[error("{0}")]
    Invalid(String),
    #[error(
        "Git does not know who you are yet. Set your name and email once in a terminal: \
         git config --global user.name \"Your Name\" and \
         git config --global user.email \"you@example.com\""
    )]
    NoIdentity,
}

pub type Result<T> = std::result::Result<T, WorkspaceError>;

#[derive(Debug)]
pub struct PreparedWorktree {
    pub path: PathBuf,
    /// Present only when this call created the worktree.
    pub base_commit: Option<String>,
    /// Present only when this call created the worktree.
    pub target_branch: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct WorkspaceReview {
    pub branch: String,
    pub base_commit: String,
    pub patch: String,
    pub truncated: bool,
    pub has_uncommitted_changes: bool,
}

#[derive(Debug, serde::Serialize)]
pub struct WorkspaceMerge {
    pub source_branch: String,
    pub target_branch: String,
    pub target_commit: String,
    pub merged: bool,
    /// Files changed differently on both sides. If not empty, nothing was merged.
    pub conflicts: Vec<String>,
}

#[derive(Default)]
pub struct Workspace {
    preparing: Mutex<()>,
}

impl Workspace {
    /// Creates or validates the dedicated worktree for one task.
    pub async fn prepare(&self, repo: &Path, task_id: TaskId) -> Result<PreparedWorktree> {
        let _preparing = self.preparing.lock().await;
        let repo = canonicalize(repo)?;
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
                target_branch: None,
            });
        }
        let target_branch = git(&repo, ["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .map_err(|_| {
                WorkspaceError::Invalid(
                    "Create a worktree from a branch, not a detached HEAD".into(),
                )
            })?
            .trim()
            .to_owned();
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
            target_branch: Some(target_branch),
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
        let repo = canonicalize(repo)?;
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
        if !is_ancestor(&path, &base_commit, "HEAD").await? {
            return Err(WorkspaceError::Invalid(format!(
                "base {base_commit} is not an ancestor of {branch}"
            )));
        }
        let has_uncommitted_changes = !checkout_is_clean(&path).await?;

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
            has_uncommitted_changes,
        })
    }

    /// Commits everything in the task's worktree to its branch. Returns the
    /// new commit, or `None` if there was nothing to commit.
    pub async fn commit(
        &self,
        repo: &Path,
        task_id: TaskId,
        message: &str,
    ) -> Result<Option<String>> {
        let _preparing = self.preparing.lock().await;
        let (_, path, _) = locate(repo, task_id).await?;
        if merge_head(&path).await?.is_file() {
            // Committing now would record files with conflict markers as resolved.
            let unmerged = git(&path, ["diff", "--name-only", "--diff-filter=U"]).await?;
            if !unmerged.trim().is_empty() {
                return Err(WorkspaceError::Invalid(format!(
                    "These files still have conflicts: {}",
                    unmerged.trim().replace('\n', ", ")
                )));
            }
        }
        if checkout_is_clean(&path).await? && !merge_head(&path).await?.is_file() {
            return Ok(None);
        }
        let identity = git_output(&path, ["var", "GIT_COMMITTER_IDENT"], 1024).await?;
        if !identity.status.success() {
            return Err(WorkspaceError::NoIdentity);
        }
        git(&path, ["add", "--all"]).await?;
        git(&path, ["commit", "--quiet", "-m", message]).await?;
        let commit = git(&path, ["rev-parse", "--verify", "HEAD"]).await?;
        Ok(Some(commit.trim().to_owned()))
    }

    /// Throws away the task's worktree and branch, including unsaved work.
    pub async fn discard(&self, repo: &Path, task_id: TaskId) -> Result<()> {
        let _preparing = self.preparing.lock().await;
        let (repo, path, branch) = locate(repo, task_id).await?;
        remove_worktree(&repo, &path, true).await?;
        git(&repo, ["branch", "-D", &branch]).await?;
        Ok(())
    }

    /// Removes a merged task's worktree and branch. Never forces: refuses if
    /// that would lose uncommitted files or commits missing from the target.
    pub async fn clean_up(&self, repo: &Path, task_id: TaskId, target_branch: &str) -> Result<()> {
        let _preparing = self.preparing.lock().await;
        let (repo, path, branch) = locate(repo, task_id).await?;
        let target = format!("refs/heads/{target_branch}");
        if !is_ancestor(&repo, &branch, &target).await? {
            return Err(WorkspaceError::Invalid(format!(
                "{branch} has work that is not merged into {target_branch}"
            )));
        }
        if !checkout_is_clean(&path).await? {
            return Err(WorkspaceError::Invalid(
                "The task worktree has uncommitted changes".into(),
            ));
        }
        // Git would delete worktrees inside this one without a word.
        let inner = path.join(".omni").join("worktrees");
        if std::fs::read_dir(inner).is_ok_and(|mut d| d.next().is_some()) {
            return Err(WorkspaceError::Invalid(
                "Subtasks of this task still have separate copies. Combine or discard them first"
                    .into(),
            ));
        }
        remove_worktree(&repo, &path, false).await?;
        // Checked against the target above; `-d` would compare with whatever
        // branch the main project happens to be on.
        git(&repo, ["branch", "-D", &branch]).await?;
        Ok(())
    }

    /// Merges a clean task branch into its original clean target branch.
    pub async fn merge(
        &self,
        repo: &Path,
        task_id: TaskId,
        base_commit: &str,
        target_branch: &str,
    ) -> Result<WorkspaceMerge> {
        let _preparing = self.preparing.lock().await;
        let repo = canonicalize(repo)?;
        let source_branch = format!("omni/{task_id}");
        let path = repo
            .join(".omni")
            .join("worktrees")
            .join(task_id.to_string());
        let path = validate(&path, &source_branch).await?;
        let base = format!("{base_commit}^{{commit}}");
        let base_commit = git(&path, ["rev-parse", "--verify", &base])
            .await?
            .trim()
            .to_owned();
        if !is_ancestor(&path, &base_commit, "HEAD").await? {
            return Err(WorkspaceError::Invalid(format!(
                "base {base_commit} is not an ancestor of {source_branch}"
            )));
        }
        if !is_ancestor(&repo, &base_commit, "HEAD").await? {
            return Err(WorkspaceError::Invalid(format!(
                "base {base_commit} is not an ancestor of {target_branch}"
            )));
        }
        let actual_target = git(&repo, ["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .map_err(|_| WorkspaceError::Invalid("The main project is not on a branch".into()))?;
        if actual_target.trim() != target_branch {
            return Err(WorkspaceError::Invalid(format!(
                "The main project is on {}, but this task started from {target_branch}",
                actual_target.trim()
            )));
        }
        if merge_head(&repo).await?.is_file() {
            return Err(WorkspaceError::Invalid(
                "The main project already has a merge in progress".into(),
            ));
        }
        if !checkout_is_clean(&path).await? {
            return Err(WorkspaceError::Invalid(
                "The task worktree has uncommitted changes. Commit or stash them before merging"
                    .into(),
            ));
        }
        if !checkout_is_clean(&repo).await? {
            return Err(WorkspaceError::Invalid(
                "The main project has uncommitted changes. Commit or stash them before merging"
                    .into(),
            ));
        }

        let source_commit = git(&path, ["rev-parse", "--verify", "HEAD"])
            .await?
            .trim()
            .to_owned();
        let mut merged = false;
        if !is_ancestor(&repo, &source_commit, "HEAD").await? {
            let output = git_output(
                &repo,
                [
                    OsStr::new("merge"),
                    OsStr::new("--no-ff"),
                    OsStr::new("--no-edit"),
                    OsStr::new(&source_branch),
                ],
                MAX_GIT_METADATA_BYTES,
            )
            .await?;
            if output.truncated || !output.status.success() {
                let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                let mut message = if detail.is_empty() {
                    format!("Git could not merge {source_branch} into {target_branch}")
                } else {
                    format!("Git could not merge {source_branch} into {target_branch}: {detail}")
                };
                if merge_head(&repo).await?.is_file() {
                    let conflicts = git(&repo, ["diff", "--name-only", "--diff-filter=U", "-z"])
                        .await
                        .unwrap_or_default();
                    match git(&repo, ["merge", "--abort"]).await {
                        Ok(_) if !conflicts.is_empty() => {
                            let target_commit = git(&repo, ["rev-parse", "--verify", "HEAD"])
                                .await?
                                .trim()
                                .to_owned();
                            return Ok(WorkspaceMerge {
                                source_branch,
                                target_branch: target_branch.into(),
                                target_commit,
                                merged: false,
                                conflicts: conflicts
                                    .split('\0')
                                    .filter(|p| !p.is_empty())
                                    .map(String::from)
                                    .collect(),
                            });
                        }
                        Ok(_) => message.push_str(". The conflicted merge was aborted"),
                        Err(error) => {
                            message.push_str(&format!(". Merge abort also failed: {error}"));
                        }
                    }
                }
                return Err(WorkspaceError::Git(message));
            }
            merged = true;
        }
        let target_commit = git(&repo, ["rev-parse", "--verify", "HEAD"])
            .await?
            .trim()
            .to_owned();
        Ok(WorkspaceMerge {
            source_branch,
            target_branch: target_branch.into(),
            target_commit,
            merged,
            conflicts: Vec::new(),
        })
    }
}

/// The real path in its familiar form. On Windows, `std::fs::canonicalize`
/// yields `\\?\C:\...`, which Git and many other programs reject.
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    let path = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && !rest.starts_with("UNC\\")
        {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(path)
}

/// The canonical repository, the task's validated worktree and its branch.
async fn locate(repo: &Path, task_id: TaskId) -> Result<(PathBuf, PathBuf, String)> {
    let repo = canonicalize(repo)?;
    let branch = format!("omni/{task_id}");
    let path = repo
        .join(".omni")
        .join("worktrees")
        .join(task_id.to_string());
    if path.symlink_metadata().is_err() {
        return Err(WorkspaceError::Invalid(
            "This task has no separate copy (it was never started, or already removed)".into(),
        ));
    }
    let path = validate(&path, &branch).await?;
    Ok((repo, path, branch))
}

async fn remove_worktree(repo: &Path, path: &Path, force: bool) -> Result<()> {
    let mut args = vec![OsStr::new("worktree"), OsStr::new("remove")];
    if force {
        args.push(OsStr::new("--force"));
    }
    args.push(path.as_os_str());
    git(repo, args).await?;
    Ok(())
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

async fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
    let output = git_output(
        repo,
        [
            OsStr::new("merge-base"),
            OsStr::new("--is-ancestor"),
            OsStr::new(ancestor),
            OsStr::new(descendant),
        ],
        1024,
    )
    .await?;
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    check_git_status(&output, false)?;
    Ok(true)
}

async fn checkout_is_clean(path: &Path) -> Result<bool> {
    let status = git_output(
        path,
        ["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
        MAX_GIT_METADATA_BYTES,
    )
    .await?;
    if status.truncated {
        return Ok(false);
    }
    check_git_status(&status, false)?;
    Ok(status.stdout.is_empty())
}

async fn merge_head(repo: &Path) -> Result<PathBuf> {
    let path = git(repo, ["rev-parse", "--git-path", "MERGE_HEAD"]).await?;
    Ok(repo.join(path.trim()))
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
    let actual = canonicalize(Path::new(top.trim()))?;
    let expected = canonicalize(path)?;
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
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash from the GUI app
    let mut child = cmd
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
        git_test(dir.path(), &["init", "--quiet", "--initial-branch=main"]);
        git_test(dir.path(), &["config", "user.name", "Omni Test"]);
        // Git for Windows may rewrite line endings by default.
        git_test(dir.path(), &["config", "core.autocrlf", "false"]);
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
        assert_eq!(prepared.target_branch.as_deref(), Some("main"));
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
        assert_eq!(reused.target_branch, None);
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
        assert!(!clean.has_uncommitted_changes);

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
        assert!(review.has_uncommitted_changes);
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
    async fn merges_committed_work_and_preserves_the_task_worktree() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        let target = prepared.target_branch.unwrap();
        let path = prepared.path;

        std::fs::write(path.join("from-task.txt"), "task\n").unwrap();
        git_test(&path, &["add", "from-task.txt"]);
        git_test(&path, &["commit", "--quiet", "-m", "task work"]);
        std::fs::write(repo.path().join("from-main.txt"), "main\n").unwrap();
        git_test(repo.path(), &["add", "from-main.txt"]);
        git_test(repo.path(), &["commit", "--quiet", "-m", "main advanced"]);

        let merged = workspace
            .merge(repo.path(), task, &base, &target)
            .await
            .unwrap();
        assert!(merged.merged);
        assert_eq!(merged.source_branch, format!("omni/{task}"));
        assert_eq!(merged.target_branch, "main");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("from-task.txt")).unwrap(),
            "task\n"
        );
        let parents = git(repo.path(), ["show", "-s", "--format=%P", "HEAD"])
            .await
            .unwrap();
        assert_eq!(parents.split_whitespace().count(), 2);
        assert_eq!(
            merged.target_commit,
            git(repo.path(), ["rev-parse", "HEAD"])
                .await
                .unwrap()
                .trim()
        );

        let repeated = workspace
            .merge(repo.path(), task, &base, &target)
            .await
            .unwrap();
        assert!(!repeated.merged);
        assert_eq!(repeated.target_commit, merged.target_commit);
        assert!(path.is_dir());
        assert_eq!(
            git(&path, ["symbolic-ref", "--short", "HEAD"])
                .await
                .unwrap()
                .trim(),
            format!("omni/{task}")
        );
    }

    #[tokio::test]
    async fn merge_refuses_staged_unstaged_and_untracked_changes() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        let target = prepared.target_branch.unwrap();
        let path = prepared.path;
        std::fs::write(path.join("task.txt"), "committed task work\n").unwrap();
        git_test(&path, &["add", "task.txt"]);
        git_test(&path, &["commit", "--quiet", "-m", "task work"]);

        for checkout in [&path, repo.path()] {
            let label = if checkout == path {
                "task worktree"
            } else {
                "main project"
            };
            std::fs::write(checkout.join("staged.txt"), "staged\n").unwrap();
            git_test(checkout, &["add", "staged.txt"]);
            let error = workspace
                .merge(repo.path(), task, &base, &target)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(label), "{error}");
            git_test(checkout, &["reset", "--quiet", "HEAD"]);
            std::fs::remove_file(checkout.join("staged.txt")).unwrap();

            std::fs::write(checkout.join("note.txt"), "unstaged\n").unwrap();
            let error = workspace
                .merge(repo.path(), task, &base, &target)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(label), "{error}");
            std::fs::write(checkout.join("note.txt"), "committed\n").unwrap();

            std::fs::write(checkout.join("untracked.txt"), "untracked\n").unwrap();
            let error = workspace
                .merge(repo.path(), task, &base, &target)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(label), "{error}");
            std::fs::remove_file(checkout.join("untracked.txt")).unwrap();
        }

        assert!(
            workspace
                .merge(repo.path(), task, &base, &target)
                .await
                .unwrap()
                .merged
        );
    }

    #[tokio::test]
    async fn merge_rejects_wrong_branches_and_invalid_ancestry() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        let target = prepared.target_branch.unwrap();
        let path = prepared.path;
        std::fs::write(path.join("task.txt"), "task\n").unwrap();
        git_test(&path, &["add", "task.txt"]);
        git_test(&path, &["commit", "--quiet", "-m", "task work"]);

        git_test(repo.path(), &["checkout", "--quiet", "-b", "other"]);
        let error = workspace
            .merge(repo.path(), task, &base, &target)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("started from main"));
        git_test(repo.path(), &["checkout", "--quiet", "main"]);
        assert!(
            workspace
                .merge(repo.path(), task, "not-a-commit", &target)
                .await
                .is_err()
        );

        std::fs::write(repo.path().join("second.txt"), "second\n").unwrap();
        git_test(repo.path(), &["add", "second.txt"]);
        git_test(repo.path(), &["commit", "--quiet", "-m", "second"]);
        let second_task = TaskId::new();
        let second = workspace.prepare(repo.path(), second_task).await.unwrap();
        git_test(repo.path(), &["reset", "--hard", "--quiet", "HEAD^"]);
        let error = workspace
            .merge(
                repo.path(),
                second_task,
                &second.base_commit.unwrap(),
                &second.target_branch.unwrap(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not an ancestor of main"));
    }

    #[tokio::test]
    async fn conflicted_merge_is_aborted_without_losing_either_branch() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let base = prepared.base_commit.unwrap();
        let target = prepared.target_branch.unwrap();
        let path = prepared.path;
        std::fs::write(path.join("note.txt"), "task version\n").unwrap();
        git_test(&path, &["add", "note.txt"]);
        git_test(&path, &["commit", "--quiet", "-m", "task edit"]);
        let source_before = git(&path, ["rev-parse", "HEAD"]).await.unwrap();

        std::fs::write(repo.path().join("note.txt"), "main version\n").unwrap();
        git_test(repo.path(), &["add", "note.txt"]);
        git_test(repo.path(), &["commit", "--quiet", "-m", "main edit"]);
        let target_before = git(repo.path(), ["rev-parse", "HEAD"]).await.unwrap();

        let result = workspace
            .merge(repo.path(), task, &base, &target)
            .await
            .unwrap();
        assert!(!result.merged);
        assert_eq!(result.conflicts, ["note.txt"]);
        assert_eq!(
            git(repo.path(), ["rev-parse", "HEAD"]).await.unwrap(),
            target_before
        );
        assert_eq!(
            git(&path, ["rev-parse", "HEAD"]).await.unwrap(),
            source_before
        );
        assert_eq!(
            std::fs::read_to_string(repo.path().join("note.txt")).unwrap(),
            "main version\n"
        );
        assert_eq!(
            std::fs::read_to_string(path.join("note.txt")).unwrap(),
            "task version\n"
        );
        assert!(!merge_head(repo.path()).await.unwrap().exists());
    }

    #[tokio::test]
    async fn commit_saves_everything_once() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let path = workspace.prepare(repo.path(), task).await.unwrap().path;
        let commit = || workspace.commit(repo.path(), task, "-m is a fine title");
        assert_eq!(commit().await.unwrap(), None);

        std::fs::write(path.join("note.txt"), "edited\n").unwrap();
        std::fs::write(path.join("new.txt"), "new\n").unwrap();
        let saved = commit().await.unwrap().expect("a commit");
        assert!(checkout_is_clean(&path).await.unwrap());
        assert!(checkout_is_clean(repo.path()).await.unwrap());
        let log = git(&path, ["log", "-1", "--format=%H %s"]).await.unwrap();
        assert_eq!(log.trim(), format!("{saved} -m is a fine title"));
        assert_eq!(commit().await.unwrap(), None);
    }

    #[tokio::test]
    async fn commit_refuses_unresolved_conflicts_then_merge_succeeds() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let path = prepared.path;
        std::fs::write(path.join("note.txt"), "task version\n").unwrap();
        workspace.commit(repo.path(), task, "task").await.unwrap();
        std::fs::write(repo.path().join("note.txt"), "main version\n").unwrap();
        git_test(repo.path(), &["commit", "--quiet", "-am", "main edit"]);

        // What the agent is asked to do: merge the target into its own copy.
        let merge = git_output(&path, ["merge", "main"], 4096).await.unwrap();
        assert!(!merge.status.success());
        let error = workspace.commit(repo.path(), task, "x").await.unwrap_err();
        assert!(error.to_string().contains("note.txt"), "{error}");
        std::fs::write(path.join("note.txt"), "both versions\n").unwrap();
        git_test(&path, &["add", "note.txt"]);
        workspace
            .commit(repo.path(), task, "resolved")
            .await
            .unwrap();

        let (base, target) = (
            prepared.base_commit.unwrap(),
            prepared.target_branch.unwrap(),
        );
        let merged = workspace
            .merge(repo.path(), task, &base, &target)
            .await
            .unwrap();
        assert!(merged.merged && merged.conflicts.is_empty());
        let text = std::fs::read_to_string(repo.path().join("note.txt")).unwrap();
        assert_eq!(text.trim_end(), "both versions");
    }

    #[tokio::test]
    async fn discard_removes_only_its_own_task() {
        let repo = repository();
        let workspace = Workspace::default();
        let (gone, kept) = (TaskId::new(), TaskId::new());
        let path = workspace.prepare(repo.path(), gone).await.unwrap().path;
        let other = workspace.prepare(repo.path(), kept).await.unwrap().path;
        std::fs::write(path.join("note.txt"), "unsaved\n").unwrap();
        std::fs::write(path.join("new.txt"), "unsaved\n").unwrap();
        std::fs::write(other.join("new.txt"), "keep\n").unwrap();

        workspace.discard(repo.path(), gone).await.unwrap();
        assert!(!path.exists());
        assert!(other.join("new.txt").exists());
        let branches = git(repo.path(), ["branch", "--list", "omni/*"])
            .await
            .unwrap();
        assert!(!branches.contains(&gone.to_string()));
        assert!(branches.contains(&kept.to_string()));
        assert!(checkout_is_clean(repo.path()).await.unwrap());
        assert!(workspace.discard(repo.path(), gone).await.is_err());
    }

    #[tokio::test]
    async fn clean_up_refuses_to_lose_work() {
        let repo = repository();
        let workspace = Workspace::default();
        let task = TaskId::new();
        let prepared = workspace.prepare(repo.path(), task).await.unwrap();
        let path = prepared.path;
        let clean_up = || workspace.clean_up(repo.path(), task, "main");
        std::fs::write(path.join("new.txt"), "work\n").unwrap();
        let error = clean_up().await.unwrap_err();
        assert!(error.to_string().contains("uncommitted"), "{error}");
        workspace.commit(repo.path(), task, "work").await.unwrap();
        let error = clean_up().await.unwrap_err();
        assert!(error.to_string().contains("not merged"), "{error}");
        assert!(path.join("new.txt").exists());

        let base = prepared.base_commit.unwrap();
        workspace
            .merge(repo.path(), task, &base, "main")
            .await
            .unwrap();
        clean_up().await.unwrap();
        assert!(!path.exists());
        assert!(repo.path().join("new.txt").exists());
    }

    #[tokio::test]
    async fn rejects_a_non_repository_before_creating_directories() {
        let dir = tempfile::tempdir().unwrap();
        let error = Workspace::default()
            .prepare(dir.path(), TaskId::new())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("git reported a problem"));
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
