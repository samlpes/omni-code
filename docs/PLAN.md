# Omni-Code — Unified Multi-AI Coding Workbench

## Context
Today you use several AI coding agents (Claude Code, Codex, Gemini/Antigravity, Kimi, DeepSeek…) in separate terminals and accounts. The goal is a single fast, cross-platform desktop app (Windows, macOS, Linux) that runs all of them under one engine. You decide which AI or subscription does which task, by hand, by rules, through a lead agent, or by racing several at once. The engine shares project context between agents, enforces one permission policy, and tracks quota and cost. The repo (`omni-code`) is currently empty. This is a personal tool first.

### Decisions agreed in the interview
| Topic | Decision |
|---|---|
| Core language | **Rust** (tokio async) |
| UI | **Tauri v2** desktop + **React + TypeScript** (Vite) |
| AI access | **Both**: drive official CLIs (to use subscriptions) and call provider APIs directly |
| Orchestration | Manual assignment, rule-based routing with fallback, lead-agent delegation, parallel race/compare. All four, delivered in stages |
| CLI display | **Hybrid**: structured stream into a unified chat where the CLI supports it; embedded PTY terminal as fallback or on demand |
| Isolation | **Per task**: git worktree or in-place (in-place is the default for quick chats) |
| MVP providers | Claude Code CLI, Codex CLI, Gemini/Antigravity CLI, OpenAI-compatible API (DeepSeek, Kimi/Moonshot, OpenRouter, Ollama) |
| Shared context | Project memory store + engine-built handoff packets, exposed to agents via a built-in MCP server |
| Permissions | One unified policy layer, mapped onto each CLI's own permission mechanisms |
| Usage/quota | Core feature that feeds routing (e.g. Claude 5h limit hit → fall back to Codex) |
| Extensibility | **Rust adapters only** (compiled in; shared protocol modules such as ACP are reused across adapters) |

## Architecture

```
┌────────────── Tauri webview (React/TS) ──────────────┐
│ Projects · Task board · Agent chat panes · xterm.js  │
│ Diff review · Approvals inbox · Usage dashboard      │
└───────────────▲──────────── IPC (commands + Channels)┘
                │  batched event stream (~16 ms coalescing)
┌───────────────┴──────────── Rust engine ─────────────┐
│ orchestrator ─ router/rules ─ lead-agent ─ race      │
│ session mgr ── adapters (trait AgentAdapter)         │
│   claude · codex · gemini · acp(shared) · openai_compat · pty_raw │
│ policy (permissions) · usage (quota/cost)            │
│ workspace (git worktrees, diffs) · store (SQLite)    │
│ memory + MCP server (rmcp) · secrets (OS keyring)    │
└──────────────────────────────────────────────────────┘
```

The engine is a library crate, so a headless CLI or TUI front end can be added later without touching the core.

## Cargo workspace layout
```
omni-code/
  Cargo.toml                 # workspace
  crates/
    omni-core/               # domain types: Project, Task, Session, AgentEvent, ProviderId, errors
    omni-adapters/           # AgentAdapter trait + one module per provider
      src/{claude.rs, codex.rs, gemini.rs, acp.rs, openai_compat/, pty_raw.rs}
    omni-agentloop/          # our own tool-using agent loop for API-only models (read/edit/grep/shell tools)
    omni-orchestrator/       # task lifecycle, routing rules, fallback, lead-agent planner, race runner
    omni-workspace/          # git worktree create/cleanup, diff, merge/discard (git CLI via tokio::process)
    omni-policy/             # permission policy model + evaluation + per-adapter mapping
    omni-usage/              # token/cost accounting, rolling quota windows, rate-limit detection
    omni-store/              # SQLite (rusqlite + r2d2 or sqlx), migrations, event log
    omni-memory/             # project knowledge store, MCP server (hand-written on hyper)
  apps/
    desktop/
      src-tauri/             # Tauri v2 shell: commands, Channels, tray, window state
      src/                   # React + TS: Zustand store, TanStack Virtual, xterm.js, Monaco diff editor
  fixtures/streams/          # recorded JSONL outputs of each CLI for adapter tests
```

## Key design points

**1. Adapter trait** (`omni-adapters`):
```rust
#[async_trait] trait AgentAdapter {
  fn id(&self) -> ProviderId;
  async fn detect(&self) -> Detection;            // installed? version? logged in?
  async fn start(&self, spec: SessionSpec) -> Result<SessionHandle>; // cwd, model, policy, mcp cfg, context packet
}
// SessionHandle: send(UserMsg), approve(ReqId, Decision), interrupt(), events: mpsc::Receiver<AgentEvent>
```
`AgentEvent` is the normalized stream: `Text`, `Thinking`, `ToolCall`, `ToolResult`, `FileEdit`, `ApprovalRequest`, `Usage`, `RateLimit`, `Done`, `Error`. Every adapter translates its native output into it.

**2. Per-provider integration (MVP)**. Each needs to be checked against the CLI's current version during implementation.
- **Claude Code**: `claude -p --input-format stream-json --output-format stream-json --verbose`, plus `--mcp-config` (our MCP server, M5) and `--permission-prompt-tool stdio` for approvals. Usage and cost come from `result` events.
- **Codex**: `codex app-server` (JSON-RPC, approvals as requests) if available, else `codex exec --json`. The policy maps to `--sandbox` / `--ask-for-approval`.
- **Gemini / Antigravity**: ACP (Agent Client Protocol, JSON-RPC over stdio) via the shared `acp.rs` module, with `session/request_permission` routed to the policy engine. The Kimi CLI also speaks ACP, so it can use the same module later.
- **OpenAI-compatible API**: `reqwest` + SSE streaming to DeepSeek, Moonshot/Kimi, OpenRouter and Ollama. Configured as base URL + key + model list. It runs inside `omni-agentloop`, so tools and policy are fully native.
- **PTY fallback**: `portable-pty` + xterm.js. Any CLI can run raw in a pane. It has limited structure (no routing intelligence), but it is always available.

**3. Isolation.** A task chooses `InPlace` or `Worktree`. Worktrees go under `<repo>/.omni/worktrees/<task-id>` on branch `omni/<task-id>`. A review screen shows the diff (Monaco) with Merge, Discard or Keep-branch. Race mode always uses worktrees.

**4. Orchestration**, delivered in stages:
- Manual: pick provider/account/model per task or session.
- Rules: an ordered TOML/JSON rule list (`match: {tags, path_glob, task_kind}` → `prefer: [providers]`). Fallback triggers on `RateLimit`, quota exhausted or a missing CLI.
- Lead agent: gets instructions with its first message and the MCP tools `subtask_propose` and `subtask_list`. The user starts the proposed subtasks; the orchestrator merges their work into the lead's worktree and sends the results as a message. There is no waiting tool, because it would run into tool timeouts and invite polling.
- Race: N providers, same prompt, separate worktrees, then a list of results with their diffs, with an optional "judge" agent that compares them.

**5. Policy.** Per project, stored in the app database (not a project file, which an agent could edit to grant itself permissions), with categories `read`, `write_in_project`, `write_outside`, `shell`, `network`, `git_push`, each set to allow/ask/deny, plus command allow-lists. One approvals inbox in the UI. Adapter mapping: Claude via its stream-json control channel (`--permission-prompt-tool stdio`), ACP via request_permission, Codex via sandbox flags (app-server approvals later), API agent loop natively. A PTY session can't be enforced, so the UI labels it "unmanaged".

**6. Usage & quota.** Each `Usage` event is stored per provider/account. Quota windows come from what the provider reports (Claude: 5h and weekly), combined with hard signals from rate-limit errors and messages. Router fallback is driven by `omni-usage::availability(provider)`. Dashboard: spend, tokens and window status per provider.

**7. Memory & handoffs.** Decisions and facts per project in SQLite, edited in the app (not in project files, which any agent could change). On handoff, the orchestrator builds a compact packet (goal, plan, decisions, relevant files, previous agent's summary) and injects it as the first message. The MCP server (local HTTP, one token per session) exposes `memory_search` and `memory_save` to every MCP-capable CLI; `task.*` follows with M6. It is written by hand because two stateless tools did not justify `rmcp` and its dependencies.

**8. Performance.** Rust handles all heavy work (process I/O, parsing, git, DB). The UI gets events through Tauri v2 `ipc::Channel` (not global emit), coalesced per animation frame. Long transcripts are virtualized with TanStack Virtual. Targets: cold start < 1s, idle engine RAM < 50 MB, 10+ concurrent sessions without UI jank.

**9. Secrets.** API keys live in the OS keyring (`keyring` crate) and never in SQLite or config files. CLI auth stays with each CLI; we only detect logged-in state.

## Milestones
1. **M0 Scaffold**: workspace, Tauri+React app, SQLite migrations, CI matrix (Win/macOS/Linux) with `cargo test`, `clippy` and a Tauri build.
2. **M1 First agent end to end**: Claude adapter, session manager, chat pane with streaming, tool-call rendering and persisted history.
3. **M2 All MVP providers**: Codex, ACP/Gemini, OpenAI-compatible + agent loop, PTY fallback pane, provider settings and detection screen.
4. **M3 Workspace & policy**: in-place/worktree choice, diff review and merge, policy engine, approvals inbox, adapter mappings. **Done.**
5. **M4 Usage & routing**: usage capture, quota windows, dashboard, rule-based routing with automatic fallback. **Done**, with keyword rules, and asking before a switch by default.
6. **M5 Memory & MCP**: project memory, handoff packets, built-in MCP server wired into Claude, Codex, ACP and API sessions. **Done**; Codex and Gemini not yet tried live.
7. **M6 Advanced orchestration**: lead-agent delegation, then parallel race and compare with optional judge. **Done**; tried live with Claude and Kimi only.
8. **M7 Packaging**: Tauri bundles (NSIS setup/dmg/AppImage+deb), auto-updater (optional), settings import/export. Unsigned installers are built on GitHub; the rest is open.

## Verification
- **Adapter unit tests**: replay recorded JSONL/ACP streams from `fixtures/streams/` through each parser and assert the normalized `AgentEvent` sequences, without needing real CLIs.
- **Fake agent binary**: a small test crate that mimics the stream-json and ACP protocols (including approval requests and rate-limit errors), used for orchestrator, policy, fallback and race integration tests.
- **Live smoke tests** (`cargo test --features live`, run by hand): start each real installed CLI with a trivial prompt in a temp repo and check that text, usage and Done events arrive.
- **Workspace tests**: create a temp git repo, then run worktree create, edit, diff, merge and discard.
- **Manual end-to-end** (`cargo tauri dev`): open a project, run the same task on Claude (in place) and Codex (worktree), approve a shell command from the inbox, simulate quota exhaustion and watch the fallback, then race 3 providers and merge the winner.
- **CI**: GitHub Actions matrix builds and tests on all three OSes on every push.

## Open items to confirm during M2
- Antigravity's CLI surface: whether it has a headless or ACP mode. If not, it starts as a PTY-only adapter.
- Codex app-server protocol stability compared with `exec --json`.

**Status after M2 (2026-12-13):**
- Kimi Code CLI (2.10) speaks ACP (`kimi acp`), so it was added as a fourth CLI provider on the shared ACP client. Gemini CLI (0.50) uses `gemini --acp`.
- Antigravity: no CLI was installed on the dev machine, so it is still open. Any CLI can already run in a terminal tab.
- Codex uses `exec --json` per turn (simpler, documented). The app-server comparison is still open. Codex was not installed on the dev machine, so the adapter is built from the documented format and needs a check against a real stream.
- Approvals: ACP permission requests and the API agent loop's gated tools already show Allow/Deny cards in the chat. The unified policy layer (M3, done) decides them automatically where the policy allows; the rest also appear in the approvals inbox.
