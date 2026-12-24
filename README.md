# Omni-Code

A desktop workbench that runs AI coding agents under one engine: Claude Code, Codex, Gemini and Kimi CLIs, and OpenAI-compatible APIs such as DeepSeek, Moonshot, OpenRouter and Ollama. You choose which subscription or model handles each task.

It is built with a Rust engine (tokio, SQLite), a Tauri v2 shell and a React + TypeScript UI.

## Layout
```
crates/omni-core          domain types: Project, Task, Session, AgentEvent, ProviderId, Endpoint
crates/omni-store         SQLite persistence + forward-only migrations
crates/omni-adapters      CLI adapters: Claude Code (stream-json), Gemini + Kimi (ACP), Codex (exec --json)
crates/omni-agentloop     built-in tool-using agent loop for OpenAI-compatible APIs
crates/omni-orchestrator  session lifecycle, event log, live streams, approvals
crates/omni-workspace     per-task worktrees: review, save, merge, discard
crates/omni-policy        permission presets and per-project rules
crates/omni-memory        notes shared by a project's agents
crates/omni-usage         usage, limits and the choice of agent
crates/omni-process       starts and stops whole process trees
crates/omni-pty           raw terminal panes (any CLI, unmanaged)
apps/desktop              Tauri app (src-tauri = Rust shell, src = React UI)
fixtures/streams          recorded agent output used by the parser tests
```

## Providers
- **Agent CLIs** use your own logins and subscriptions. Sign in once in a terminal (`claude`, `codex login`, `gemini`, `kimi login`); Omni-Code finds the CLIs on PATH and in their default install folders. Override a location with `OMNI_CLAUDE_BIN`, `OMNI_CODEX_BIN`, `OMNI_GEMINI_BIN` or `OMNI_KIMI_BIN`.
- **API endpoints** are added under *Agents → ⚙* (presets for DeepSeek, Moonshot, OpenRouter and Ollama). Keys are stored in the OS keyring (Keychain, Credential Manager, Secret Service), never in Omni-Code's database.
- **Terminals**: any of the CLIs, or a shell, can also run raw in a terminal tab. Omni-Code can't track usage or enforce permissions there.

## Prerequisites
- Rust stable (MSVC toolchain on Windows), Node 20+
- Windows: Visual Studio C++ Build Tools and WebView2 (included with Windows 11)
- Linux: `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libdbus-1-dev pkg-config`

> **Windows note:** if **Smart App Control** is on, it blocks the unsigned build scripts and test binaries that cargo produces (`os error 4551`). Turn it off under *Windows Security → App & browser control*, or build in WSL/Docker.

## Run
```sh
cargo test --workspace            # engine tests
cd apps/desktop
npm install
npm run tauri dev                 # launches the desktop app
```

The app database lives in the OS app-data directory (`omni.db`).
