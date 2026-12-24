# Omni-Code: guide for coding agents

## Project overview and current scope

Omni-Code is a cross-platform desktop workbench for running Claude Code, Codex, Gemini, Kimi, and OpenAI-compatible API providers (DeepSeek, OpenRouter, Ollama, and others) behind one Rust engine. The user chooses the subscription or model for each task.

Milestones M0 (scaffold) and M1 (Claude Code streaming chat) are implemented. The UI supports projects, tasks, multiple sessions per task, provider detection, live Claude chat, queued follow-ups, interruption, stopping/resuming conversations, tool-call rendering, and token/cost display. Worktree tasks run in dedicated per-task Git worktrees and have a Changes review tab with clean-only merge; changes can be saved, merged, discarded and cleaned up in the app.

M2 provider support is integrated across the desktop shell and React frontend: Claude, Codex, shared ACP (Gemini/Kimi), configured OpenAI-compatible API adapters, endpoint/keyring settings, and unmanaged PTY terminals are available. M3 adds the unified permission policy and approvals inbox. M4 adds usage, limits, automatic provider choice and handing tasks over. M5 adds project memory and the MCP server. M6 adds races (several agents on one task) and lead agents that propose subtasks. Packaging remains roadmap work.

The stack is Rust 2024 with Tokio, Tauri v2, React 19, TypeScript, and Vite. SQLite is embedded through `rusqlite` (bundled SQLite), and serde defines the IPC/persistence formats.

## Repository layout

```text
Cargo.toml                         Cargo workspace and shared dependency versions
Cargo.lock                         Locked Rust dependencies
crates/omni-core/                  Shared domain types and normalized agent events
crates/omni-store/                 SQLite store and forward-only migrations
crates/omni-adapters/              AgentAdapter contract and CLI protocol adapters
crates/omni-agentloop/             OpenAI-compatible API loop and built-in tools
crates/omni-policy/                Permission presets, project policy, and evaluation
crates/omni-process/               Whole-process-tree spawn and kill
crates/omni-memory/                Shared project notes and the local MCP server
crates/omni-usage/                 Quota, limits, and routing settings
crates/omni-pty/                   Raw unmanaged pseudo-terminal sessions
crates/omni-workspace/             Per-task Git worktree creation, review, and safe merge
crates/omni-orchestrator/          Session lifecycle, persistence, and event broadcast
apps/desktop/
  package.json / package-lock.json Frontend scripts and locked npm dependencies
  src/App.tsx                      Project/task navigation and provider detection
  src/TaskView.tsx                 Session tabs and launcher
  src/Chat.tsx                     Streaming chat and tool-call UI
  src/Review.tsx                   Changes tab: save, merge, discard, clean up
  src/Approvals.tsx                Approvals inbox
  src/Permissions.tsx              Project permission editor
  src/Memory.tsx                   Project memory: list, add, edit, delete notes
  src/Team.tsx                     Attempts of a race, subtasks of a lead agent
  src/Usage.tsx                    Usage totals and limits
  src/RoutingForm.tsx              Project agent order, limit behavior, rules
  src/LimitCard.tsx                Offers other agents after a limit
  src/terminals.ts                 Terminal state kept outside React
  src/chatState.ts                 Pure reducer for history/live event batches
  src/chatState.test.ts            Vitest reducer tests
  src/api.ts                       Typed Tauri wrappers and TS mirrors of Rust types
  vite.config.ts                   Vite/Tauri development-server configuration
  tsconfig.json                    Strict frontend TypeScript settings
  src-tauri/
    src/main.rs                    Native executable entry point
    src/lib.rs                     Tauri setup, adapter registry, command registration
    src/commands.rs                Project/task commands and shared command errors
    src/sessions.rs                Session commands, approvals, and Channel streaming
    src/team.rs                    Races and subtasks
    src/providers.rs               Endpoint settings and OS-keyring API keys
    src/terminal.rs                PTY commands and Channel output
    tauri.conf.json                Window, frontend build, and bundle configuration
    capabilities/default.json      Main-window Tauri permissions
fixtures/streams/
  claude/                          Recorded Claude stream-json fixtures
  codex/                           Codex exec fixture (hand-written from the spec)
  acp/                               Recorded Gemini/Kimi ACP transcripts
docs/PLAN.md                       Original product/architecture plan, written before implementation
.github/workflows/ci.yml           Cross-platform CI
README.md                          User-facing setup and run instructions
CLAUDE.md                          Additional implementation notes and roadmap
```

The Cargo workspace uses resolver 3 and includes `crates/*` plus `apps/desktop/src-tauri`. Workspace crates share version `0.1.0`, edition 2024, the MIT license, and `publish = false`. Put new engine crates under `crates/` and shared dependency versions in root `[workspace.dependencies]`. The root release profile enables LTO, one codegen unit, optimization level 3, stripping, and abort-on-panic.

## Runtime architecture

1. `App.tsx`, `TaskView.tsx`, and `Chat.tsx` call the typed wrappers in `apps/desktop/src/api.ts`.
2. `src-tauri/src/lib.rs` opens `<OS app-data dir>/omni.db`, wraps the store in `Arc`, calls `recover_after_restart`, constructs `SessionManager` with compiled-in adapters, and manages `AppState`.
3. Project/task commands live in `commands.rs`; session commands live in `sessions.rs`. They validate input and call the store or session manager.
4. An adapter starts a provider process and translates native output into `AgentEvent`. `SessionManager` pumps each running agent's events, persists completed events, and broadcasts `Envelope { session_id, seq, event }` values.
5. `attach_session` subscribes before loading history, sends a `reset: true` snapshot, then streams live envelopes through a Tauri `Channel` in approximately 16 ms batches. On broadcast lag it sends a fresh history snapshot.
6. The pure `chatState.ts` reducer deduplicates persisted events by `seq`, accumulates ephemeral deltas, pairs tool results with calls, and turns batches into renderable chat items.

`Store` owns one `rusqlite::Connection` behind a `Mutex`. It enables WAL, `synchronous = NORMAL`, foreign keys, and a five-second busy timeout. Foreign keys cascade deletion from projects to tasks, sessions, and events. Application exit calls `SessionManager::stop_all` and `PtyManager::close_all`; startup recovery closes sessions left active by a previous process and moves running tasks to review.

### `omni-core`

- Contains plain serde-serializable data shared by IPC and storage.
- `ProjectId`, `TaskId`, and `SessionId` are transparent UUIDv7 newtypes generated by `id_type!` in `ids.rs`.
- `model.rs` defines projects, hierarchical tasks, sessions, launch options, isolation modes, statuses, and OpenAI-compatible `Endpoint` configuration. Endpoint names are stable lowercase IDs; endpoint records contain base URL/model IDs but never API keys. Text-backed enums use `str_enum!` for matching `as_str`/`FromStr` implementations.
- `ProviderId` has two deliberately different representations:
  - Serde/IPC JSON is adjacently tagged with `kind` and `endpoint`, for example `{ "kind": "open_ai_compat", "endpoint": "deepseek" }`.
  - `Display`/`FromStr` provides the compact database form, for example `claude_code`, `kimi`, `openai_compat:deepseek`, or `pty:kimi`.
- `AgentEvent` is the normalized provider-independent contract. Its serde JSON uses a `type` tag, and `kind()` returns the stable indexed event-log tag.
- Streaming invariant: text/thinking events with `delta: true` are ephemeral UI updates and are never persisted. A `delta: false` event with the complete content follows and becomes history. `Started` carries the provider-native conversation id used for resume; `Exited` terminates each process run's event stream.

### `omni-adapters`

- `AgentAdapter` provides `detect` and `start`; `AgentSession` contains an input sender and event receiver. Inputs cover user messages, interruption, approval answers, and shutdown.
- `process.rs` is the shared newline-JSON stdio driver. Protocol implementations are synchronous state machines, while the driver owns spawning, stdin/stdout, a bounded stderr tail, kill-on-shutdown/drop, and the final `Exited` event.
- `claude/` runs one long-lived `claude -p --input-format stream-json --output-format stream-json --include-partial-messages` process per launch. It sends messages and interrupt control requests over stdin and resumes with `--resume <native id>`. `$OMNI_CLAUDE_BIN` overrides the executable.
- `codex/` runs `codex exec --json` once per queued turn, using `codex exec resume <thread id>` for continuation. `$OMNI_CODEX_BIN` overrides the executable. Its fixture is based on the documented format; replace/check it against a real recording before relying on protocol details. Presets map to `--sandbox`; it cannot ask mid-turn.
- `acp/` shares JSON-RPC handshake, prompt, streaming, tool, permission, cancellation, and resume logic between Gemini (`gemini --acp`) and Kimi (`kimi acp`). Binary overrides are `$OMNI_GEMINI_BIN` and `$OMNI_KIMI_BIN`. Presets run the agent in its `default` mode and advertise `fs.writeTextFile`: Kimi edits files inside a Git project without a permission request, so every `fs/write_text_file` goes through the policy and `process.rs` saves the file (`Out::Save`). A write the user already approved through `request_permission` is not asked twice. Native `plan` mode doesn't advertise it.
- Parse into `serde_json::Value` where protocols evolve so unknown fields and event types can be ignored safely. Keep provider-native shapes out of the UI, store, and orchestrator.

### `omni-agentloop`

- `ApiAdapter` implements `AgentAdapter` for OpenAI-compatible Chat Completions endpoints. `api.rs` streams SSE text/reasoning/tool-call deltas and usage through `reqwest`; each SSE line is capped at 1 MiB before buffering to reject malformed responses without unbounded memory growth. The first configured model is the default when no session model is supplied.
- `history.rs` rebuilds API message history from persisted `AgentEvent`s on resume and inserts placeholder tool results for calls interrupted before completion.
- `tools.rs` defines `read_file`, `list_dir`, `search`, `write_file`, `edit_file`, and `run_shell`. File paths are confined to the session root, searches respect `.gitignore`, and outputs are bounded.
- `gate` classifies each tool call with `omni-policy`; anything not plainly allowed or denied becomes an `ApprovalRequest`, answered through `AgentInput::Approve`.
- `KeyLookup` is a callback so the desktop can retrieve endpoint keys from the OS keyring without storing them in `Endpoint` or SQLite. Do not replace this with keys in endpoint configuration.
- `tests/api_loop.rs` uses a local mock HTTP server and temporary project directories to exercise streaming, tool rounds, approvals, interruption, history, and error/rate-limit handling without a real provider.

### `omni-pty`

- `PtyManager` wraps `portable-pty` with open/write/resize/close operations and reader/waiter threads. Output is UTF-8 text followed by one exit notification; incomplete UTF-8 sequences are held between reads.
- Raw terminals run a shell or a discovered Claude/Codex/Gemini/Kimi CLI and stream through a separate Tauri `Channel`. They bypass `AgentEvent`, persistence, policy, and approvals and must be labeled `unmanaged`.
- Windows `.cmd`/`.bat` programs run through `cmd.exe /c`; Unix tests cover real PTY execution, and a platform-independent test covers split UTF-8 input.

### `omni-workspace`

- `Workspace::prepare` creates `<repo>/.omni/worktrees/<task-id>` from committed `HEAD` on branch `omni/<task-id>` using the Git CLI. A newly created worktree returns its base commit and original target branch for one-time persistence on `Task`; existing values are never overwritten. New worktrees require a branch, not detached HEAD.
- Preparation, review, and merge share an async mutex. Symlinked/non-directory paths are rejected; unrelated or stale worktrees produce errors rather than destructive repair.
- `Workspace::review` compares the recorded base with committed, staged, unstaged, and non-ignored untracked files. Git output is capped at 1 MiB while reading, external diff/textconv helpers are disabled, and truncation is explicit. Legacy worktrees without a base cannot be reviewed safely.
- `Workspace::merge` requires clean source and target checkouts, the original target branch, valid base ancestry, no existing merge, and no live managed task sessions (checked by the desktop command). It uses `--no-ff --no-edit`, treats already merged as a no-op, and aborts a conflicted merge it created. It never auto-commits, stashes or pushes. `commit` saves all changes in the task worktree only. `discard` permanently deletes the task's worktree and branch (the UI confirms first; the task becomes Cancelled and can't restart). `clean_up` removes a merged task's worktree and branch with Git's non-forced removal. A conflicted merge is aborted and returns the conflicting files, which the UI can hand to the agent to resolve in its own copy.
- Never use reset, prune, or automatic deletion here; only the confirmed `discard` may drop unmerged work. Existing task edits and branches are preserved. Real temporary-Git-repository tests cover creation, concurrent/idempotent reuse, local-edit preservation, complete reviews, clean/dirty merges, wrong branches, ancestry, conflict abort, and output limits.

### `omni-policy`

- `Preset` (`ask`, `auto_edit`, `read_only`, `full_auto`), `Decision` (`allow`/`ask`/`deny`) and `ProjectPolicy` (preset for new sessions, per-`ApprovalKind` overrides, allowed commands). `decide` gives the answer; allowed commands never match a line with shell chaining or substitution. Writes to `.git`, `.omni` and agent config folders count as `Other`, so auto-edit still asks. Policies live in SQLite (`policies` table), never in the project, so an agent can't grant itself permissions.

### `omni-memory`

- Shared notes of a project (`Note`: decision or fact; SQLite only, never project files). `briefing` puts them in front of the first message of every agent run (the event log keeps only the user's message; CLI commands starting with `/` are left alone). `Server` is a hand-written stateless MCP server (streamable HTTP, plain JSON replies, 127.0.0.1, random port) with the tools `memory_search` and `memory_save`. Each run gets a `Grant`: a token tied to its project, task, provider and preset, revoked when the run ends. Notes are written by agents and read by others, so they are always presented as background, one line each, and never affect permissions. `ApprovalKind::Memory` is allowed by every preset; a project can deny it, which the server enforces itself because not every agent asks. Agents can replace each other's notes but not those the user wrote or edited (`author` is NULL).
- `SessionSpec.tools` hands the MCP server to every agent: Claude by `--mcp-config`, Codex by `-c mcp_servers.omni-code.*`, ACP agents by `mcpServers` (if they support HTTP), API models through `omni-agentloop/src/remote.rs`. The token goes through `OMNI_MCP_TOKEN` or stdin, never through arguments. `own_tool` recognizes requests for these tools.

### `omni-usage`

- `ProviderState` (quota windows, current `Limit`), `ProviderUsage` totals and `Routing` (provider order, `on_limit` = `ask`/`switch`, keyword rules; JSON per project in SQLite). `ProviderState::at(now)` expires windows and limits; a limit without a known end lasts 15 minutes. API endpoints are only in `order` if the user added them, because they cost money.

### `omni-orchestrator`

- Every `ApprovalRequest` passes through the policy: allow/deny is answered at once and logged with `decided`, and only `ask` reaches the user. Open requests from all sessions are published by `watch_approvals`. Policy edits apply to running sessions.
- `SessionManager` is a clonable `Arc`-based owner of adapters, live inputs, broadcast streams, and the store.
- One pump task per running process appends non-delta events to SQLite, which assigns zero-based per-session `seq`, then broadcasts persisted and ephemeral events. A per-session recording mutex keeps append and broadcast in the same order across concurrent producers.
- Run-generation numbers prevent an old process's pump from overwriting state for a newer run of the same session.
- Sending to a stopped/crashed session relaunches it with the latest stored native conversation id and prior event history; API adapters rebuild their request context from that history. A task with no provider is routed (see below).
- `set_adapter`/`remove_adapter` support endpoint configuration at runtime without changing running sessions. Provider probes run concurrently, and `approve` forwards approval decisions to live agents.
- `team.rs` runs races and lead agents (`TaskKind::{Race, Lead}`; children point to them by `Task.parent_id`).
  Race: 2 to 4 worktree tasks with the same prompt; `judge` starts a `read_only` session on the parent with anonymous, capped patches.
  Lead: always in a worktree, with the extra MCP tools `subtask_propose` (creates a Draft child, starts nothing; at most 4 open) and `subtask_list`. Only the user starts subtasks (`start_subtasks`, which first commits the lead's work). Their worktrees are nested in the lead's, so always get a task's checkout from `SessionManager::home`, never from `project.root`.
  When a turn ends (`turn_ended`, spawned by the pump) and every started subtask has finished normally, `hand_in` commits and merges them into the lead's branch and sends the lead one message with the results; conflicts are left to the lead. A subtask that failed, was interrupted or hit a limit waits for the user, who can also hand in by hand (needed after an app restart, since `waiting` is in memory only). A lead is told only after a subtask's turn has ended, which prevents endless loops.
  `git worktree remove` silently deletes nested worktrees, so `Workspace::clean_up` refuses while any exist, and `SessionManager::{discard, clean_up}` handle subtasks first.
- `routing.rs` picks the provider for tasks without one (first matching rule, then the order; skips providers that are missing, signed out or limited), lists `alternatives`, and on a limit continues with the next provider if the project says `switch`. `continue_with` ends the old session, starts a new one in the same `cwd` with the summary from `handoff.rs`, and logs `SwitchedTo` in the old one. Switching never loosens permissions; Codex is skipped for "Ask first" because it can't ask.
- `track_usage` writes `usage_log` (kept when a project is removed) and `provider_state`. `Quota` events are stored per provider only: never logged or broadcast.
- Worktree tasks call `Workspace::prepare` before creating the session and store the isolated path as `Session.cwd`, so all adapters resume in the same checkout. In-place tasks keep the project root. Delegation and racing are not implemented here yet.

### `omni-store`

- Migrations are SQL strings in `src/migrations.rs`, tracked with `PRAGMA user_version` and applied transactionally. Append migrations; never edit a shipped migration.
- Schema 1 creates `projects`, `tasks`, `sessions`, and `events`; schema 2 adds JSON-encoded session launch options; schema 3 adds OpenAI-compatible endpoint metadata (never API keys); schema 4 adds nullable task worktree base commits; schema 5 adds nullable original target branches; schema 6 adds per-project permission policies; schema 7 adds `usage_log`, `provider_state` and per-project `routing`; schema 8 adds `notes`.
- `append_event` returns a zero-based per-session sequence number and asserts that deltas are not persisted. `list_events` returns `(seq, event)` pairs.
- Timestamps are UTC RFC 3339 strings with microsecond precision. IDs, enum values, paths, options, and event payloads use text/JSON columns.
- Row-mapping closures extract raw optional strings; parsing happens outside the rusqlite closure so malformed values become `StoreError` values.
- Use parameterized SQL and preserve the store's not-found, duplicate-project, corruption, JSON, and core parse error distinctions.

### Desktop IPC and UI conventions

- Keep command wrappers thin. `CmdError` crosses IPC as a plain string and is displayed by the UI.
- Register every new command in `tauri::generate_handler!` in `src-tauri/src/lib.rs`, add a typed wrapper in `src/api.ts`, and mirror every affected Rust serde type in TypeScript, including new providers and `AgentEvent` variants.
- Tauri converts top-level snake_case Rust command argument names to camelCase JavaScript keys (`project_id` becomes `projectId`). Fields inside a struct argument remain snake_case; `NewTask.project_id` stays `project_id` inside `{ task: ... }`.
- Add required plugin permissions to `src-tauri/capabilities/default.json`.
- Stream session events with `ipc::Channel`, not global `emit`. Preserve subscribe-before-history, sequence deduplication, reset, lag recovery, and detach behavior.
- Keep `chatState.ts` free of React so its batch/reducer behavior remains directly unit-testable.
- Do not create modules whose names differ only by capitalization; Windows filesystems cannot distinguish them reliably.
- The frontend uses function components and local hook state; no router or external state library is present.

## Prerequisites

- Rust stable; on Windows, use the MSVC toolchain.
- Node.js `^20.19.0` or `>=22.12.0` and npm (the locked Vite version's engine requirement). CI uses Node.js 22.
- Windows: Visual Studio C++ Build Tools and WebView2 (included with Windows 11).
- Linux: `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf`.
- Running real CLI agents requires the corresponding vendor CLI to be installed and authenticated. API providers require a configured endpoint/model and, where needed, an OS-keyring API key. Adapter tests use fixtures, fakes, and local mock servers instead.

On Windows, Smart App Control can block unsigned Cargo build scripts and test binaries with `os error 4551`. Disable it under Windows Security → App & browser control, or verify Rust in WSL/Docker. `CLAUDE.md` contains the documented Docker fallback with Linux packages and cached Cargo volumes.

## Install, build, and run

Run Rust commands from the repository root. Run npm/Tauri commands from `apps/desktop`.

```sh
cd apps/desktop
npm ci
npm test
npm run build          # TypeScript check + Vite output in apps/desktop/dist
npm run tauri dev      # Complete desktop app; starts Vite automatically
npm run tauri build    # Native release bundles; runs frontend build first
```

The Vite-only commands are `npm run dev` and `npm run preview`; they do not exercise native IPC. Vite uses fixed port 1420 (`strictPort`) and port 1421 for HMR when `TAURI_DEV_HOST` is set.

Build the frontend before Rust checks that compile `omni-desktop`: `tauri::generate_context!()` expects `apps/desktop/dist` to exist. CI runs `npm ci`, `npm test`, and `npm run build` before Clippy and Rust tests.

The runtime database is `omni.db` in the operating system's application-data directory. `app_info` reports its path and schema version. Removing a project leaves its files untouched but cascades deletion of its tasks, sessions, and events from the database.

## Formatting, linting, and tests

```sh
# From the repository root
cargo fmt --all
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Focused Rust tests
cargo test -p omni-store
cargo test -p omni-adapters claude::parser
cargo test -p omni-agentloop
cargo test -p omni-orchestrator --test fake_claude

# From apps/desktop
npm test
npm run build
```

- Rust unit tests live beside implementation code in `#[cfg(test)]` modules. Store tests use in-memory databases or `tempfile::tempdir()`.
- Adapter parser tests replay fixtures and assert normalized `AgentEvent` sequences without requiring real CLIs. Keep new recorded fixtures free of personal paths/secrets and reduce initialization records to the fields needed by tests.
- `omni-orchestrator/tests/fake_claude.rs` is Unix-only. It uses a temporary executable shell script to exercise start, streaming, persistence, multiple turns, stop, resume, and missing-binary failure without a real Claude installation.
- Frontend tests use Vitest. `chatState.test.ts` covers delta/final replacement, history/live deduplication, reset, tool pairing, usage totals, and tool summaries. `npm run build` type-checks and bundles; it is not a substitute for tests.
- `omni-workspace` tests create real temporary Git repositories. `fake_claude.rs` also proves a worktree session stores and uses its isolated `cwd`.
- Future verification in `docs/PLAN.md` includes broader fake-agent integration tests and manual live CLI smoke tests behind a `live` feature. That live feature and the full fake-agent harness do not exist yet.
- TypeScript is strict and rejects unused locals/parameters and switch fallthrough. Follow existing double-quote/semicolon style and typed API boundaries; use `rustfmt` for Rust.

CI runs on pushes to `main` and pull requests. It runs frontend tests/build plus Clippy and Rust tests on Ubuntu 24.04, macOS, and Windows; formatting is checked on Linux. Clippy warnings are errors. There is no separate deployment or release workflow.

## Required AI progress handoffs

Every AI agent that works on this repository must add a short handoff in `progress/` before finishing, including review-only sessions. Name it `YYYY-MM-DDTHH-MM-SS±HHMM-<ai-name>.md` using the current local time, and never overwrite an earlier handoff.

Each handoff must state the local timestamp, AI/agent name, and model used (if the exact model identifier is unavailable, say so rather than guessing). In the simplest useful terms, list the goal, changed files or findings, verification commands and results, and anything the next agent still needs to know.

## Required plain-language communication with the user

The user is not a technical or IT specialist. Everything addressed to the user (chat replies, summaries, questions, and the "what changed" parts of progress handoffs) must be simple and non-technical:

- Lead with what it means for the user: what changed, what works now, what is still broken, and whether they need to do anything.
- Keep technical terms where they are useful, but explain each one briefly in plain words the first time, e.g. "worktree (a separate copy of the project where an agent can work without touching your main files)".
- Prefer short sentences and everyday words over jargon, acronyms, and code. Show code, commands, or file paths only when the user needs them, and say what they are for.
- When asking the user to decide something, explain the options and their trade-offs in plain terms and recommend one.

This applies only to communication. Code, code comments, commit messages, and technical documentation such as this file stay precise and technical.

## Security and data-handling conventions

- Endpoint API keys are stored through the `keyring` crate in the OS keyring (Keychain, Credential Manager, or Secret Service), under service `dev.omnicode.desktop` and account `endpoint:<name>`. SQLite stores only endpoint metadata and `has_key` is reported separately. Never put keys in SQLite, source control, fixtures, or logs. CLI authentication remains with each vendor CLI.
- Session permission modes are `omni-policy` presets (plus native `plan`). `full_auto` never asks; do not silently select permissive modes. Claude may still run what the user's own Claude settings allow without asking the app.
- The main window currently has `core:default`, `opener:default`, and `dialog:allow-open` permissions. Grant only permissions required by new features.
- `tauri.conf.json` currently sets `security.csp` to `null`; reassess this before introducing remote or untrusted frontend content.
- Project paths supplied to `add_project` are validated as directories and canonicalized. Preserve cross-platform path handling, including Windows verbatim-path normalization.
- Treat `omni.db` and recorded streams as user data. Preserve migration compatibility, sanitize new fixtures, and keep cascade behavior explicit.

## Planned architecture and invariants

M7 packaging is under way: `.github/workflows/installers.yml` builds and tries out unsigned installers. Signing, an auto-updater and settings import/export are open.

When implementing roadmap items:

- Providers are compiled-in Rust adapters behind `AgentAdapter`. Do not introduce TOML provider manifests or WASM provider plugins; shared protocols such as ACP belong in reusable modules.
- Prefer structured CLI modes (`claude` stream-json, Codex app-server/exec JSON, ACP). A raw PTY is the fallback and must be labeled `unmanaged` by the policy layer.
- Keep event streaming on Tauri `ipc::Channel`, coalesced per frame, and preserve the ephemeral-delta/persisted-final contract.
- Worktrees live under `<repo>/.omni/worktrees/<task-id>` on branch `omni/<task-id>`; race mode always uses worktrees.
- Keep provider-specific output behind `AgentEvent`, heavy process/git/DB work in Rust, and credentials in the OS keyring.
- Keep the engine usable as a library so a headless CLI or TUI can be added without rewriting core logic.
