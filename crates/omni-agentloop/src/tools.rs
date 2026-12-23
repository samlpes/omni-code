//! The tools the built-in agent can call, their JSON schemas, the interim
//! permission policy (replaced by the unified policy layer in M3) and their
//! execution. Every path is confined to the session's working directory.

use omni_core::{AgentEvent, ApprovalKind};
use omni_process::Tree;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

const MAX_OUTPUT: usize = 60_000;
const MAX_READ_LINES: usize = 2_000;
const MAX_READ_BYTES: u64 = 10 * 1024 * 1024;
const MAX_MATCHES: usize = 200;
const MAX_LIST: usize = 500;

/// Interim permission policy, chosen per session (`SessionOptions::permission_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Ask before writing files or running commands.
    Ask,
    /// Write files freely, ask before commands.
    AutoEdit,
    /// Never ask.
    Yolo,
    /// No writes, no commands.
    ReadOnly,
}

impl Policy {
    pub fn parse(mode: Option<&str>) -> Self {
        match mode {
            Some("auto_edit") => Self::AutoEdit,
            Some("yolo") => Self::Yolo,
            Some("read_only") => Self::ReadOnly,
            _ => Self::Ask,
        }
    }
}

/// Whether a call may run.
#[derive(Debug, PartialEq)]
pub enum Gate {
    Allow,
    Ask(ApprovalKind, String),
    Deny(String),
}

pub fn definitions() -> Value {
    let f = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({"type": "function", "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required},
        }})
    };
    json!([
        f(
            "read_file",
            "Read a text file. Returns numbered lines.",
            json!({
                "path": {"type": "string", "description": "Path relative to the project root"},
                "offset": {"type": "integer", "description": "First line (1-based)"},
                "limit": {"type": "integer", "description": "Maximum lines (default 2000)"},
            }),
            &["path"]
        ),
        f(
            "list_dir",
            "List a directory. Directories end with /.",
            json!({"path": {"type": "string", "description": "Directory, default the project root"}}),
            &[]
        ),
        f(
            "search",
            "Search file contents with a regular expression (respects .gitignore). Returns path:line: text.",
            json!({
                "pattern": {"type": "string"},
                "path": {"type": "string", "description": "Directory to search, default the project root"},
                "glob": {"type": "string", "description": "Only files matching this glob, e.g. *.rs"},
            }),
            &["pattern"]
        ),
        f(
            "write_file",
            "Create or overwrite a file with the given content.",
            json!({"path": {"type": "string"}, "content": {"type": "string"}}),
            &["path", "content"]
        ),
        f(
            "edit_file",
            "Replace exact text in a file. old_text must match exactly once unless replace_all is true.",
            json!({
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean"},
            }),
            &["path", "old_text", "new_text"]
        ),
        f(
            "run_shell",
            "Run a shell command in the project root and return its output and exit code.",
            json!({
                "command": {"type": "string"},
                "timeout_secs": {"type": "integer", "description": "Default 120, max 600"},
            }),
            &["command"]
        ),
    ])
}

/// Decides whether a call needs approval under `policy`.
pub fn gate(name: &str, args: &Value, root: &Path, policy: Policy) -> Gate {
    let arg = |k: &str| args[k].as_str().unwrap_or_default().to_string();
    match name {
        "write_file" | "edit_file" => {
            if resolve(root, &arg("path")).is_err() {
                return Gate::Deny(format!("{} is outside the project", arg("path")));
            }
            match policy {
                Policy::ReadOnly => Gate::Deny("this session is read-only".into()),
                Policy::Ask => Gate::Ask(
                    ApprovalKind::WriteInProject,
                    format!(
                        "{} {}",
                        if name == "write_file" {
                            "Write"
                        } else {
                            "Edit"
                        },
                        arg("path")
                    ),
                ),
                Policy::AutoEdit | Policy::Yolo => Gate::Allow,
            }
        }
        "run_shell" => match policy {
            Policy::ReadOnly => Gate::Deny("this session is read-only".into()),
            Policy::Yolo => Gate::Allow,
            Policy::Ask | Policy::AutoEdit => {
                Gate::Ask(ApprovalKind::Shell, format!("Run: {}", arg("command")))
            }
        },
        _ => Gate::Allow,
    }
}

pub struct Outcome {
    pub output: String,
    pub is_error: bool,
    pub edit: Option<AgentEvent>,
}

impl Outcome {
    fn ok(output: String) -> Self {
        Self {
            output: truncate(output),
            is_error: false,
            edit: None,
        }
    }
    fn err(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: true,
            edit: None,
        }
    }
}

/// Programs that shell commands left running in the background. They may
/// outlive their command, but are killed when the session (this value) ends.
#[derive(Default)]
pub struct Background(Mutex<Vec<Tree>>);

impl Background {
    fn keep(&self, tree: Tree) {
        let mut trees = self.0.lock().unwrap_or_else(|p| p.into_inner());
        // Forget finished groups so their ids are never signalled after reuse.
        trees.retain(Tree::is_alive);
        if tree.is_alive() {
            trees.push(tree);
        }
    }
}

pub async fn execute(name: &str, args: &Value, root: &Path, background: &Background) -> Outcome {
    let root = root.to_path_buf();
    let args = args.clone();
    let name = name.to_string();
    if name == "run_shell" {
        return run_shell(&args, &root, background).await;
    }
    tokio::task::spawn_blocking(move || match name.as_str() {
        "read_file" => read_file(&args, &root),
        "list_dir" => list_dir(&args, &root),
        "search" => search(&args, &root),
        "write_file" => write_file(&args, &root),
        "edit_file" => edit_file(&args, &root),
        other => Outcome::err(format!("unknown tool `{other}`")),
    })
    .await
    .unwrap_or_else(|e| Outcome::err(format!("tool crashed: {e}")))
}

/// Joins `p` onto `root` and normalizes it lexically; errors if it leaves `root`.
pub fn resolve(root: &Path, p: &str) -> Result<PathBuf, String> {
    let joined = if Path::new(p).is_absolute() {
        PathBuf::from(p)
    } else {
        root.join(p)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    if out.starts_with(root) {
        Ok(out)
    } else {
        Err(format!("{p} is outside the project"))
    }
}

fn check_confined(real_root: &Path, real_path: &Path, p: &str) -> Result<(), String> {
    if real_path.starts_with(real_root) {
        Ok(())
    } else {
        Err(format!("{p} is outside the project"))
    }
}

fn resolve_existing(root: &Path, p: &str) -> Result<PathBuf, String> {
    let path = resolve(root, p)?;
    let real_root = root
        .canonicalize()
        .map_err(|e| format!("cannot access project root: {e}"))?;
    let real_path = path
        .canonicalize()
        .map_err(|e| format!("cannot access {p}: {e}"))?;
    check_confined(&real_root, &real_path, p)?;
    Ok(path)
}

fn resolve_write(root: &Path, p: &str) -> Result<PathBuf, String> {
    let path = resolve(root, p)?;
    let real_root = root
        .canonicalize()
        .map_err(|e| format!("cannot access project root: {e}"))?;

    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            let real_path = path
                .canonicalize()
                .map_err(|e| format!("cannot access {p}: {e}"))?;
            check_confined(&real_root, &real_path, p)?;
            return Ok(path);
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("cannot access {p}: {e}"));
        }
        Err(_) => {}
    }

    let mut ancestor = path
        .parent()
        .ok_or_else(|| format!("cannot access {p}: missing parent"))?;
    loop {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| format!("cannot access {p}: missing parent"))?;
            }
            Err(e) => return Err(format!("cannot access {p}: {e}")),
        }
    }
    let real_ancestor = ancestor
        .canonicalize()
        .map_err(|e| format!("cannot access {p}: {e}"))?;
    check_confined(&real_root, &real_ancestor, p)?;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", rel(root, parent)))?;
        let real_parent = parent
            .canonicalize()
            .map_err(|e| format!("cannot access {p}: {e}"))?;
        check_confined(&real_root, &real_parent, p)?;
    }
    Ok(path)
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn truncate(mut s: String) -> String {
    if s.len() > MAX_OUTPUT {
        let cut = (0..=MAX_OUTPUT)
            .rev()
            .find(|&i| s.is_char_boundary(i))
            .unwrap_or(0);
        s.truncate(cut);
        s.push_str("\n… (output truncated)");
    }
    s
}

fn read_file(args: &Value, root: &Path) -> Outcome {
    let path = match resolve_existing(root, args["path"].as_str().unwrap_or_default()) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    // Output is capped far below this anyway; don't load huge files to find out.
    match std::fs::metadata(&path) {
        Ok(m) if m.len() > MAX_READ_BYTES => {
            return Outcome::err(format!(
                "{} is {} bytes; read_file handles up to {MAX_READ_BYTES}. Use search or run_shell instead",
                rel(root, &path),
                m.len()
            ));
        }
        Ok(_) => {}
        Err(e) => return Outcome::err(format!("cannot read {}: {e}", rel(root, &path))),
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return Outcome::err(format!("cannot read {}: {e}", rel(root, &path))),
    };
    let text = String::from_utf8_lossy(&bytes);
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"]
        .as_u64()
        .map_or(MAX_READ_LINES, |l| l as usize)
        .min(MAX_READ_LINES);
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .skip(offset - 1)
        .take(limit)
        .map(|(i, l)| format!("{}\t{l}", i + 1))
        .collect();
    Outcome::ok(lines.join("\n"))
}

fn list_dir(args: &Value, root: &Path) -> Outcome {
    let path = match resolve_existing(root, args["path"].as_str().unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let entries = match std::fs::read_dir(&path) {
        Ok(e) => e,
        Err(e) => return Outcome::err(format!("cannot list {}: {e}", rel(root, &path))),
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                format!("{name}/")
            } else {
                name
            }
        })
        .collect();
    names.sort();
    let total = names.len();
    names.truncate(MAX_LIST);
    let mut out = names.join("\n");
    if total > MAX_LIST {
        out.push_str(&format!("\n… {} more", total - MAX_LIST));
    }
    Outcome::ok(out)
}

fn search(args: &Value, root: &Path) -> Outcome {
    let re = match regex::Regex::new(args["pattern"].as_str().unwrap_or_default()) {
        Ok(r) => r,
        Err(e) => return Outcome::err(format!("invalid pattern: {e}")),
    };
    let base = match resolve_existing(root, args["path"].as_str().unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let mut walk = ignore::WalkBuilder::new(&base);
    if let Some(g) = args["glob"].as_str().filter(|g| !g.is_empty()) {
        let mut ob = ignore::overrides::OverrideBuilder::new(&base);
        if let Err(e) = ob.add(g) {
            return Outcome::err(format!("invalid glob: {e}"));
        }
        match ob.build() {
            Ok(o) => {
                walk.overrides(o);
            }
            Err(e) => return Outcome::err(format!("invalid glob: {e}")),
        }
    }
    let mut hits = Vec::new();
    'files: for entry in walk.build().filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|t| t.is_file())
            || entry.metadata().is_ok_and(|m| m.len() > 2_000_000)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue; // binary or unreadable
        };
        for (i, line) in text.lines().enumerate() {
            if re.is_match(line) {
                let line: String = line.chars().take(300).collect();
                hits.push(format!("{}:{}: {line}", rel(root, entry.path()), i + 1));
                if hits.len() >= MAX_MATCHES {
                    hits.push(format!("… stopped at {MAX_MATCHES} matches"));
                    break 'files;
                }
            }
        }
    }
    if hits.is_empty() {
        Outcome::ok("no matches".into())
    } else {
        Outcome::ok(hits.join("\n"))
    }
}

fn write_file(args: &Value, root: &Path) -> Outcome {
    let path = match resolve_write(root, args["path"].as_str().unwrap_or_default()) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let content = args["content"].as_str().unwrap_or_default();
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    match std::fs::write(&path, content) {
        Ok(()) => Outcome {
            edit: Some(file_edit(root, &path, &old, content)),
            ..Outcome::ok(format!(
                "wrote {} bytes to {}",
                content.len(),
                rel(root, &path)
            ))
        },
        Err(e) => Outcome::err(format!("cannot write {}: {e}", rel(root, &path))),
    }
}

fn edit_file(args: &Value, root: &Path) -> Outcome {
    let path = match resolve_existing(root, args["path"].as_str().unwrap_or_default()) {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let old_text = args["old_text"].as_str().unwrap_or_default();
    let new_text = args["new_text"].as_str().unwrap_or_default();
    let all = args["replace_all"].as_bool().unwrap_or(false);
    let old = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => return Outcome::err(format!("cannot read {}: {e}", rel(root, &path))),
    };
    if old_text.is_empty() {
        return Outcome::err("old_text is empty");
    }
    let n = old.matches(old_text).count();
    if n == 0 {
        return Outcome::err("old_text was not found in the file");
    }
    if n > 1 && !all {
        return Outcome::err(format!(
            "old_text matches {n} times; include more context or set replace_all"
        ));
    }
    let new = if all {
        old.replace(old_text, new_text)
    } else {
        old.replacen(old_text, new_text, 1)
    };
    match std::fs::write(&path, &new) {
        Ok(()) => Outcome {
            edit: Some(file_edit(root, &path, &old, &new)),
            ..Outcome::ok(format!(
                "replaced {n} occurrence(s) in {}",
                rel(root, &path)
            ))
        },
        Err(e) => Outcome::err(format!("cannot write {}: {e}", rel(root, &path))),
    }
}

fn file_edit(root: &Path, path: &Path, old: &str, new: &str) -> AgentEvent {
    let r = rel(root, path);
    let diff = similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{r}"), &format!("b/{r}"))
        .to_string();
    AgentEvent::FileEdit {
        path: r,
        diff: Some(diff),
    }
}

/// Keeps the first and last part of a stream and counts what falls between,
/// so a command's memory use stays bounded however much it prints.
#[derive(Default)]
struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Capped {
    const HALF: usize = MAX_OUTPUT / 4;

    fn push(&mut self, mut bytes: &[u8]) {
        let room = Self::HALF - self.head.len();
        let (head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head.extend_from_slice(head);
        bytes = rest;
        self.tail.extend(bytes);
        let excess = self.tail.len().saturating_sub(Self::HALF);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    fn text(&self) -> String {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        if self.dropped == 0 {
            return String::from_utf8_lossy(&[self.head.as_slice(), &tail].concat()).into_owned();
        }
        format!(
            "{}\n… ({} bytes omitted) …\n{}",
            String::from_utf8_lossy(&self.head),
            self.dropped,
            String::from_utf8_lossy(&tail)
        )
    }
}

type Stream = (Arc<Mutex<Capped>>, tokio::task::JoinHandle<()>);

/// Collects a stream until it closes. Not aborted when the command ends: a
/// background child that still writes to it must not get a broken pipe.
fn collect(mut from: impl AsyncRead + Unpin + Send + 'static) -> Stream {
    let capped = Arc::new(Mutex::new(Capped::default()));
    let to = capped.clone();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 8 * 1024];
        while let Ok(n @ 1..) = from.read(&mut buf).await {
            to.lock().unwrap_or_else(|p| p.into_inner()).push(&buf[..n]);
        }
    });
    (capped, task)
}

async fn run_shell(args: &Value, root: &Path, background: &Background) -> Outcome {
    let command = args["command"].as_str().unwrap_or_default();
    if command.trim().is_empty() {
        return Outcome::err("command is empty");
    }
    let secs = args["timeout_secs"].as_u64().unwrap_or(120).clamp(1, 600);
    // cmd.exe does its own parsing; MSVC-style argument quoting would turn
    // `git commit -m "msg"` into literal `\"msg\"`, so pass the line verbatim.
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").raw_arg(command);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let (mut child, tree) = match Tree::spawn(&mut cmd) {
        Ok(spawned) => spawned,
        Err(e) => return Outcome::err(format!("cannot run the command: {e}")),
    };
    let (out, mut out_task) = collect(child.stdout.take().expect("stdout piped"));
    let (err, mut err_task) = collect(child.stderr.take().expect("stderr piped"));
    let status = tokio::time::timeout(Duration::from_secs(secs), child.wait()).await;
    if status.is_err() {
        tree.kill();
    }
    // Output normally ends with the command; a background child keeps it open.
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        let _ = (&mut out_task).await;
        let _ = (&mut err_task).await;
    })
    .await;
    let read = |c: &Mutex<Capped>| c.lock().unwrap_or_else(|p| p.into_inner()).text();
    let mut text = read(&out);
    let err = read(&err);
    if !err.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&err);
    }
    let code = match status {
        Err(_) => {
            text.push_str(&format!("\n[timed out after {secs}s]"));
            return Outcome::err(text.trim_start());
        }
        Ok(Err(e)) => return Outcome::err(format!("cannot run the command: {e}")),
        Ok(Ok(status)) => status.code(),
    };
    background.keep(tree);
    text.push_str(&match code {
        Some(c) => format!("\n[exit code {c}]"),
        None => "\n[terminated by a signal]".into(),
    });
    Outcome {
        is_error: code != Some(0),
        ..Outcome::ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confines_paths() {
        let root = Path::new("/work/proj");
        assert_eq!(
            resolve(root, "src/../a.txt").unwrap(),
            PathBuf::from("/work/proj/a.txt")
        );
        assert!(resolve(root, "../other/a.txt").is_err());
        assert!(resolve(root, "/etc/passwd").is_err());
    }

    #[test]
    fn policy_gates() {
        let root = Path::new("/work/proj");
        let w = json!({"path": "a.txt", "content": ""});
        let sh = json!({"command": "ls"});
        assert!(matches!(
            gate("write_file", &w, root, Policy::Ask),
            Gate::Ask(ApprovalKind::WriteInProject, _)
        ));
        assert_eq!(gate("write_file", &w, root, Policy::AutoEdit), Gate::Allow);
        assert!(matches!(
            gate("run_shell", &sh, root, Policy::AutoEdit),
            Gate::Ask(ApprovalKind::Shell, _)
        ));
        assert!(matches!(
            gate("run_shell", &sh, root, Policy::ReadOnly),
            Gate::Deny(_)
        ));
        let outside = json!({"path": "../x", "content": ""});
        assert!(matches!(
            gate("write_file", &outside, root, Policy::Yolo),
            Gate::Deny(_)
        ));
        assert_eq!(gate("read_file", &w, root, Policy::ReadOnly), Gate::Allow);
    }

    #[tokio::test]
    async fn file_tools() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bg = Background::default();
        let w = execute(
            "write_file",
            &json!({"path": "sub/a.txt", "content": "one\ntwo\n"}),
            root,
            &bg,
        )
        .await;
        assert!(!w.is_error, "{}", w.output);
        assert!(
            matches!(w.edit, Some(AgentEvent::FileEdit { ref path, diff: Some(ref d) }) if path == "sub/a.txt" && d.contains("+two"))
        );
        let r = execute("read_file", &json!({"path": "sub/a.txt"}), root, &bg).await;
        assert_eq!(r.output, "1\tone\n2\ttwo");
        let e = execute(
            "edit_file",
            &json!({"path": "sub/a.txt", "old_text": "two", "new_text": "three"}),
            root,
            &bg,
        )
        .await;
        assert!(!e.is_error, "{}", e.output);
        let s = execute("search", &json!({"pattern": "thr+ee"}), root, &bg).await;
        assert_eq!(s.output, "sub/a.txt:2: three");
        let l = execute("list_dir", &json!({}), root, &bg).await;
        assert_eq!(l.output, "sub/");
        let missing = execute(
            "edit_file",
            &json!({"path": "sub/a.txt", "old_text": "zzz", "new_text": ""}),
            root,
            &bg,
        )
        .await;
        assert!(missing.is_error);
        let sh = execute("run_shell", &json!({"command": "echo hi"}), root, &bg).await;
        assert!(!sh.is_error && sh.output.starts_with("hi"), "{}", sh.output);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_tools_reject_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = project.path();
        let bg = Background::default();
        std::fs::write(outside.path().join("secret.txt"), "outside").unwrap();
        symlink(outside.path(), root.join("escape")).unwrap();

        let calls = [
            ("read_file", json!({"path": "escape/secret.txt"})),
            ("list_dir", json!({"path": "escape"})),
            ("search", json!({"pattern": "outside", "path": "escape"})),
            (
                "write_file",
                json!({"path": "escape/new.txt", "content": "bad"}),
            ),
            (
                "edit_file",
                json!({"path": "escape/secret.txt", "old_text": "outside", "new_text": "bad"}),
            ),
        ];
        for (name, args) in calls {
            let result = execute(name, &args, root, &bg).await;
            assert!(result.is_error, "{name} followed an escaping symlink");
        }
        assert_eq!(
            std::fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
            "outside"
        );
        assert!(!outside.path().join("new.txt").exists());

        symlink(outside.path().join("dangling.txt"), root.join("dangling")).unwrap();
        let dangling = execute(
            "write_file",
            &json!({"path": "dangling", "content": "bad"}),
            root,
            &bg,
        )
        .await;
        assert!(dangling.is_error);
        assert!(!outside.path().join("dangling.txt").exists());

        std::fs::write(root.join("inside.txt"), "inside").unwrap();
        symlink(root.join("inside.txt"), root.join("inside-link")).unwrap();
        let internal = execute("read_file", &json!({"path": "inside-link"}), root, &bg).await;
        assert!(!internal.is_error, "{}", internal.output);
        assert_eq!(internal.output, "1\tinside");
    }

    #[test]
    fn capped_output_keeps_both_ends() {
        let mut c = Capped::default();
        c.push(b"start");
        for _ in 0..100 {
            c.push(&[b'x'; 5000]);
        }
        c.push(b"end");
        assert!(c.head.len() + c.tail.len() <= MAX_OUTPUT / 2);
        let text = c.text();
        assert!(text.starts_with("start") && text.ends_with("end"));
        assert!(text.contains("bytes omitted"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_children_neither_time_out_nor_outlive_the_session() {
        let root = std::env::temp_dir();
        let bg = Background::default();
        let args = json!({"command": "sleep 60 & echo started", "timeout_secs": 5});
        let r = execute("run_shell", &args, &root, &bg).await;
        assert!(
            !r.is_error && r.output.starts_with("started"),
            "{}",
            r.output
        );
        let tree = bg.0.lock().unwrap().pop().expect("still running");
        assert!(tree.is_alive());
        tree.kill();
        for _ in 0..100 {
            if !tree.is_alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the background child survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_returns_partial_output() {
        let args = json!({"command": "echo partial; sleep 60", "timeout_secs": 1});
        let r = execute(
            "run_shell",
            &args,
            &std::env::temp_dir(),
            &Background::default(),
        )
        .await;
        assert!(r.is_error);
        assert!(r.output.starts_with("partial") && r.output.contains("timed out after 1s"));
    }
}
