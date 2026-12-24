//! Agent Client Protocol (ACP) adapters. Gemini CLI (`gemini --acp`) and Kimi
//! Code (`kimi acp`) speak the same protocol, so they share [`AcpClient`] and
//! differ only in binary, arguments and login hint.

mod client;

pub use client::{AcpClient, AcpConfig};

use crate::{AdapterError, AgentAdapter, AgentSession, Detection, SessionSpec, process};
use async_trait::async_trait;
use omni_core::ProviderId;
use std::path::{Path, PathBuf};

pub struct AcpAdapter {
    provider: ProviderId,
    binary: PathBuf,
    args: Vec<String>,
    login_hint: String,
}

impl AcpAdapter {
    /// Gemini CLI. `$OMNI_GEMINI_BIN` overrides the binary.
    pub fn gemini() -> Self {
        Self {
            provider: ProviderId::Gemini,
            binary: crate::bin::resolve("OMNI_GEMINI_BIN", "gemini", &[]),
            args: vec!["--acp".into()],
            login_hint: "Gemini CLI is not signed in: run `gemini` in a terminal once to log in, \
                         or set GEMINI_API_KEY."
                .into(),
        }
    }

    /// Kimi Code CLI. `$OMNI_KIMI_BIN` overrides the binary.
    pub fn kimi() -> Self {
        Self {
            provider: ProviderId::Kimi,
            binary: crate::bin::resolve("OMNI_KIMI_BIN", "kimi", &[".kimi-code/bin"]),
            args: vec!["acp".into()],
            login_hint: "Kimi Code is not signed in: run `kimi login` in a terminal.".into(),
        }
    }

    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }
}

#[async_trait]
impl AgentAdapter for AcpAdapter {
    fn provider(&self) -> ProviderId {
        self.provider.clone()
    }

    async fn detect(&self) -> Detection {
        crate::detect_binary(self.provider(), &self.binary).await
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        let client = AcpClient::new(AcpConfig {
            cwd: spec.cwd.display().to_string(),
            resume: spec.resume.clone(),
            mode: spec
                .options
                .permission_mode
                .clone()
                .filter(|m| !m.is_empty()),
            model: spec.model.clone().filter(|m| !m.is_empty()),
            login_hint: self.login_hint.clone(),
            tools: spec.tools.clone(),
        });
        process::run(&self.binary, &self.args, &spec, client)
    }
}
