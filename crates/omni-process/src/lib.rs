//! Process trees: killing a child together with its descendants.
//!
//! Killing only the direct child leaves the rest running (npm's `.cmd` shims
//! on Windows start `node.exe`; shells start commands), and those leftovers
//! keep the child's pipes open. Unix uses a process group, Windows a job
//! object. A descendant that moves itself to a new group escapes on Unix.

use tokio::process::{Child, Command};

/// A process and its descendants. Dropping it kills whatever is left of them.
pub struct Tree(imp::Tree);

impl Tree {
    /// Spawns `cmd` as the root of a new tree.
    pub fn spawn(cmd: &mut Command) -> std::io::Result<(Child, Tree)> {
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd.spawn()?;
        // A child that was not polled yet always has an id.
        let tree = Tree::adopt(child.id().unwrap_or(0));
        Ok((child, tree))
    }

    /// Takes over a running process. On Unix, `pid` must lead its own group.
    pub fn adopt(pid: u32) -> Tree {
        Tree(imp::Tree::adopt(pid))
    }

    /// Kills every process in the tree. Does nothing if all have exited.
    pub fn kill(&self) {
        self.0.kill();
    }

    /// Whether any process of the tree is still running.
    pub fn is_alive(&self) -> bool {
        self.0.is_alive()
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(unix)]
mod imp {
    pub struct Tree(libc::pid_t);

    impl Tree {
        pub fn adopt(pid: u32) -> Self {
            Self(libc::pid_t::try_from(pid).unwrap_or(0))
        }

        pub fn kill(&self) {
            // A process forked while the signal is being delivered can miss
            // it, so repeat until the group is gone (or only zombies are left).
            for _ in 0..5 {
                if !self.signal(libc::SIGKILL) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        pub fn is_alive(&self) -> bool {
            self.signal(0)
        }

        fn signal(&self, signal: libc::c_int) -> bool {
            // Groups 0 and 1 would mean our own group and init.
            // SAFETY: killpg takes plain integers and touches no memory.
            self.0 > 1 && unsafe { libc::killpg(self.0, signal) } == 0
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// `None` if the job could not be set up; callers still kill the child itself.
    pub struct Tree(Option<OwnedHandle>);

    impl Tree {
        pub fn adopt(pid: u32) -> Self {
            // SAFETY: null attributes and name are allowed; the returned
            // handles are checked and owned before use; `info` outlives the call.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Self(None);
                }
                let job = OwnedHandle::from_raw_handle(job);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of_val(&info) as u32,
                );
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if configured == 0 || process.is_null() {
                    return Self(None);
                }
                let process = OwnedHandle::from_raw_handle(process);
                let assigned =
                    AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle());
                Self((assigned != 0).then_some(job))
            }
        }

        pub fn kill(&self) {
            if let Some(job) = &self.0 {
                // SAFETY: the job handle is owned and open.
                unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
            }
        }

        pub fn is_alive(&self) -> bool {
            let Some(job) = &self.0 else { return false };
            // SAFETY: `info` is writable and its exact size is passed.
            unsafe {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let ok = QueryInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of_val(&info) as u32,
                    std::ptr::null_mut(),
                );
                ok != 0 && info.ActiveProcesses > 0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    /// A shell that starts a long-running child sharing its stdout.
    fn nested() -> Command {
        #[cfg(unix)]
        let cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", "echo up; sleep 60 & wait"]);
            c
        };
        #[cfg(windows)]
        let cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo up& ping -n 60 127.0.0.1"]);
            c
        };
        cmd
    }

    #[tokio::test]
    async fn kill_reaches_grandchildren() {
        let mut cmd = nested();
        cmd.stdin(Stdio::null()).stdout(Stdio::piped());
        let (mut child, tree) = Tree::spawn(&mut cmd).unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut buf = [0u8; 64];
        assert!(out.read(&mut buf).await.unwrap() > 0);
        assert!(tree.is_alive());

        tree.kill();
        child.wait().await.unwrap();
        // The pipe closes only once the grandchild is gone too.
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), out.read_to_end(&mut rest))
            .await
            .expect("a grandchild kept the pipe open")
            .unwrap();
    }
}
