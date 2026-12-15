# Omni-Code

Omni-Code is a Rust/Tauri desktop workbench for running Claude Code, Codex,
Gemini, Kimi, and OpenAI-compatible agents through a shared engine.

## Build and test

Run Rust commands from the repository root.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Run focused Rust tests with a crate and an optional test-name filter:

```sh
cargo test -p omni-store
cargo test -p omni-store project_task_session_event_flow
cargo test -p omni-adapters claude::parser
cargo test -p omni-agentloop
cargo test -p omni-orchestrator --test fake_claude
```

Run frontend commands from `apps/desktop`. Use Node.js 22 to match CI.

```sh
npm ci
npm test
npm test -- chatState.test.ts
npm run build
npm run tauri dev
npm run tauri build
```

- `npm run dev` and `npm run preview` are Vite-only and do not exercise Tauri
  IPC.
- Build `apps/desktop/dist` before Rust checks that compile `omni-desktop`;
  `tauri::generate_context!()` requires the frontend output.
- CI runs frontend tests/build, Rust formatting, Clippy, and all Rust tests on
  Ubuntu, macOS, and Windows.
- On Windows, Smart App Control can block unsigned Cargo binaries with
  `os error 4551`. The repository documents a Docker fallback in `CLAUDE.md`.

## Architecture

The Cargo workspace contains the engine crates plus the Tauri application:

- `crates/omni-core` defines shared serde types: IDs, projects/tasks/sessions,
  `ProviderId`, `Endpoint`, launch options, and normalized `AgentEvent`.
- `crates/omni-store` owns SQLite persistence and forward-only migrations.
- `crates/omni-adapters` implements the `AgentAdapter` contract and provider
  protocols. Claude uses stream JSON, Codex uses exec JSON, and Gemini/Kimi
  share ACP protocol code.
- `crates/omni-agentloop` implements the OpenAI-compatible Chat Completions
  loop, built-in tools, policy gates, and resume history reconstruction.
- `crates/omni-orchestrator` owns session lifecycle, live adapter processes,
  event persistence, run generations, and broadcast envelopes.
- `crates/omni-pty` manages unmanaged PTY terminals.
- `apps/desktop/src-tauri` is the native shell: setup, thin commands, keyring
  access, provider registration, PTY commands, and Tauri channels.
- `apps/desktop/src` is the React UI. `api.ts` is the typed IPC boundary,
  while `chatState.ts` is a pure, unit-testable event reducer.

The runtime flow is:

1. React calls typed wrappers in `apps/desktop/src/api.ts`.
2. Tauri commands validate inputs and call `Store` or `SessionManager`.
3. An adapter starts a provider process and translates provider-native output
   into `AgentEvent`.
4. `SessionManager` persists completed events with per-session sequence
   numbers, then broadcasts `Envelope { session_id, seq, event }`.
5. Session attachments subscribe before loading history. Live state is sent
   through Tauri `ipc::Channel` batches, with lag recovery and sequence
   deduplication.
6. `chatState.ts` turns those batches into renderable chat items.

## Repository conventions

### Shared types and provider identity

- `ProviderId` has two representations. Serde/IPC uses an adjacently tagged
  object, such as `{"kind":"open_ai_compat","endpoint":"deepseek"}`. Display
  and `FromStr` use compact database strings such as `claude_code`,
  `openai_compat:deepseek`, or `pty:kimi`. Keep Rust and `api.ts` in sync.
- Text-backed enums use the `str_enum!` macro and expose `as_str`/`FromStr`.
- UUID IDs are the transparent v7 newtypes from `omni-core::ids`.
- `AgentEvent` is the provider-independent boundary used by storage,
  orchestration, and UI code. Do not leak provider-native shapes above the
  adapter layer.

### Streaming and persistence

- Text and thinking events with `delta: true` are ephemeral. Never persist
  them. A later `delta: false` event with the complete content becomes history.
- The store assigns a zero-based per-session `seq` to persisted events.
  Ephemeral envelopes may have `seq: null`.
- `Started` holds the provider-native conversation ID for resume. `Exited`
  ends the process event stream.
- On resume, CLI adapters may use their provider-native conversation ID. API
  adapters rebuild context from persisted `AgentEvent` history.
- Run-generation numbers prevent an older process pump from overwriting state
  for a newer run of the same session.
- Sending to a stopped or crashed session relaunches it from persisted native
  ID and history.

### Tauri IPC

- Keep command wrappers thin and return `CmdError`-compatible plain strings for
  user-visible IPC failures.
- Register every Tauri command in `src-tauri/src/lib.rs`
  `generate_handler!`.
- Mirror Rust serde types and every new `AgentEvent` variant in
  `apps/desktop/src/api.ts`.
- Top-level Rust argument names map to camelCase in JavaScript. Fields inside a
  struct argument remain snake_case; for example, `NewTask.project_id` remains
  `project_id` inside the `{ task: ... }` argument.
- Add required Tauri plugin permissions to
  `src-tauri/capabilities/default.json`.
- Preserve subscribe-before-history behavior for session channels, plus
  sequence deduplication, reset batches, lag recovery, and detach handling.
- Use Tauri `Channel` for session and terminal streams, not global `emit`.

### Frontend

- Keep `apps/desktop/src/chatState.ts` independent of React; it is the pure
  reducer for history and live batches.
- Frontend components use function components and local hook state; there is no
  router or external state library.
- Use strict TypeScript and the existing double-quote/semicolon style.
- Lazy-load terminal UI where bundle size matters.
- Do not create modules whose names differ only by capitalization.

### SQLite and migrations

- `omni-store::Store` wraps one `rusqlite::Connection` in a mutex with WAL,
  `synchronous = NORMAL`, foreign keys, and a five-second busy timeout.
- Append SQL migrations to `migrations.rs`; never edit a shipped migration.
- Parse optional raw row strings outside `rusqlite` closures so malformed
  stored values become `StoreError` values.
- Preserve cascade behavior and existing not-found, duplicate-project,
  corruption, JSON, and core parse error distinctions.
- `append_event` asserts that delta events are not persisted.

### Credentials and process safety

- API endpoint keys belong in the OS keyring under
  `dev.omnicode.desktop`, account `endpoint:<name>`. Never put keys in SQLite,
  source control, fixtures, or logs.
- `Endpoint` records store only metadata and a separate `has_key` status.
- Claude's `bypassPermissions` permits shell operations. Do not silently
  choose permissive modes.
- API tool file paths must stay within the session root. Keep shell and write
  operations behind the interim API approval policy.
- PTY terminals are unmanaged: they bypass `AgentEvent`, persistence, policy,
  and approvals and must be labeled as such.

### Fixtures and tests

- Adapter tests replay files under `fixtures/streams/{claude,acp,codex}/`.
  Keep fixture paths and secrets removed; sanitize personal data.
- Parse evolving provider JSON through `serde_json::Value` and ignore unknown
  fields and event types.
- Frontend tests cover the chat reducer in `chatState.test.ts`.
- The API loop tests use a local mock HTTP server and temporary directories.
- `fake_claude.rs` is Unix-only and exercises lifecycle behavior without a real
  Claude installation.
