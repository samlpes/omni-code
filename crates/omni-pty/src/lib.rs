//! Raw terminal sessions. Any CLI can run here exactly as in a normal
//! terminal; Omni-Code passes bytes through and cannot see or enforce what the
//! agent does, so these sessions are labelled "unmanaged" in the UI.

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Debug, thiserror::Error)]
pub enum PtyError {
    #[error("terminal error: {0}")]
    Pty(String),
    #[error("terminal {0} is not open")]
    NotFound(u64),
}

fn err(e: impl std::fmt::Display) -> PtyError {
    PtyError::Pty(e.to_string())
}

pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub cols: u16,
    pub rows: u16,
}

/// Terminal output: UTF-8 text chunks, then `Exit` once.
pub enum Output {
    Data(String),
    Exit(Option<u32>),
}

struct Term {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

#[derive(Default, Clone)]
pub struct PtyManager {
    next: Arc<AtomicU64>,
    terms: Arc<Mutex<HashMap<u64, Term>>>,
}

impl PtyManager {
    fn terms(&self) -> MutexGuard<'_, HashMap<u64, Term>> {
        self.terms.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts `spec` in a new terminal; `on_output` runs on background threads.
    pub fn open(
        &self,
        spec: Spec,
        on_output: impl FnMut(Output) + Send + 'static,
    ) -> Result<u64, PtyError> {
        let pair = native_pty_system()
            .openpty(size(spec.cols, spec.rows))
            .map_err(err)?;
        let mut cmd = windows_shim(&spec.program, &spec.args);
        cmd.cwd(&spec.cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        let mut child = pair.slave.spawn_command(cmd).map_err(err)?;
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().map_err(err)?;
        let writer = pair.master.take_writer().map_err(err)?;
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.terms().insert(
            id,
            Term {
                master: pair.master,
                writer,
                killer: child.clone_killer(),
            },
        );

        let on_output = Arc::new(Mutex::new(on_output));
        let emit = on_output.clone();
        let reader_thread = std::thread::Builder::new()
            .name(format!("pty-{id}-read"))
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                let mut pending: Vec<u8> = Vec::new();
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            pending.extend_from_slice(&buf[..n]);
                            let text = take_utf8(&mut pending);
                            if !text.is_empty() {
                                (*emit.lock().unwrap_or_else(|p| p.into_inner()))(Output::Data(
                                    text,
                                ));
                            }
                        }
                    }
                }
            })
            .map_err(err)?;
        // The waiter owns the child. Dropping the master once it exits is what
        // ends the reader on Windows (ConPTY keeps the pipe open otherwise).
        let terms = self.terms.clone();
        std::thread::Builder::new()
            .name(format!("pty-{id}-wait"))
            .spawn(move || {
                let code = child.wait().ok().map(|s| s.exit_code());
                let term = terms.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
                drop(term);
                let _ = reader_thread.join();
                (*on_output.lock().unwrap_or_else(|p| p.into_inner()))(Output::Exit(code));
            })
            .map_err(err)?;
        Ok(id)
    }

    pub fn write(&self, id: u64, data: &str) -> Result<(), PtyError> {
        let mut terms = self.terms();
        let t = terms.get_mut(&id).ok_or(PtyError::NotFound(id))?;
        t.writer.write_all(data.as_bytes()).map_err(err)?;
        t.writer.flush().map_err(err)
    }

    pub fn resize(&self, id: u64, cols: u16, rows: u16) -> Result<(), PtyError> {
        let terms = self.terms();
        let t = terms.get(&id).ok_or(PtyError::NotFound(id))?;
        t.master.resize(size(cols, rows)).map_err(err)
    }

    /// Kills the program; the reader thread then reports `Exit`.
    pub fn close(&self, id: u64) -> Result<(), PtyError> {
        let mut terms = self.terms();
        let t = terms.get_mut(&id).ok_or(PtyError::NotFound(id))?;
        t.killer.kill().map_err(err)
    }

    pub fn close_all(&self) {
        for t in self.terms().values_mut() {
            let _ = t.killer.kill();
        }
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows: rows.max(2),
        cols: cols.max(10),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// `.cmd`/`.bat` shims (npm-installed CLIs on Windows) must run through cmd.exe.
fn windows_shim(program: &std::path::Path, args: &[String]) -> CommandBuilder {
    let ext = program
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if cfg!(windows) && matches!(ext.as_deref(), Some("cmd") | Some("bat")) {
        let mut c = CommandBuilder::new("cmd.exe");
        c.arg("/c");
        c.arg(program);
        c.args(args);
        c
    } else {
        let mut c = CommandBuilder::new(program);
        c.args(args);
        c
    }
}

/// Removes and returns the longest valid UTF-8 prefix of `buf`, keeping an
/// incomplete trailing sequence for the next read. Invalid bytes become U+FFFD.
fn take_utf8(buf: &mut Vec<u8>) -> String {
    let mut out = String::new();
    loop {
        match std::str::from_utf8(buf) {
            Ok(s) => {
                out.push_str(s);
                buf.clear();
                return out;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                out.push_str(std::str::from_utf8(&buf[..valid]).expect("validated"));
                match e.error_len() {
                    None => {
                        buf.drain(..valid); // incomplete: wait for more bytes
                        return out;
                    }
                    Some(bad) => {
                        out.push('\u{FFFD}');
                        buf.drain(..valid + bad);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn utf8_split_across_reads() {
        let bytes = "héllo".as_bytes();
        let mut buf = bytes[..2].to_vec(); // "h" + first byte of "é"
        assert_eq!(take_utf8(&mut buf), "h");
        buf.extend_from_slice(&bytes[2..]);
        assert_eq!(take_utf8(&mut buf), "éllo");
        let mut bad = vec![b'a', 0xff, b'b'];
        assert_eq!(take_utf8(&mut bad), "a\u{FFFD}b");
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_program() {
        let m = PtyManager::default();
        let (tx, rx) = mpsc::channel();
        m.open(
            Spec {
                program: "sh".into(),
                args: vec!["-c".into(), "echo hi-from-pty".into()],
                cwd: std::env::temp_dir(),
                cols: 80,
                rows: 24,
            },
            move |o| {
                let _ = tx.send(o);
            },
        )
        .unwrap();
        let mut text = String::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Output::Data(d) => text.push_str(&d),
                Output::Exit(code) => {
                    assert_eq!(code, Some(0));
                    break;
                }
            }
        }
        assert!(text.contains("hi-from-pty"), "{text:?}");
    }
}
