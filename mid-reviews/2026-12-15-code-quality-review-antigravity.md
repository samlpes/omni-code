# Omni-Code: Codebase Audit & Next Steps

## 1. What Has Been Built
- **Core & Storage (`omni-core`, `omni-store`)**: Domain types (`Project`, `Task`, `Session`, `ProviderId`, `AgentEvent`), UUIDv7 IDs, and forward-only SQLite migrations (`rusqlite` with WAL, foreign keys, and busy timeout).
- **Adapters & Agent Loop (`omni-adapters`, `omni-agentloop`, `omni-pty`)**:
  - `claude/` (`stream-json` long-lived process), `codex/` (`exec --json`), and shared `acp/` (Gemini/Kimi JSON-RPC).
  - `omni-agentloop`: OpenAI-compatible Chat Completions SSE loop with confined file/search/shell tools and OS-keyring `KeyLookup`.
  - `omni-pty`: Unmanaged pseudo-terminal sessions via `portable-pty`.
- **Orchestrator & Desktop Shell (`omni-orchestrator`, `apps/desktop/src-tauri`)**:
  - `SessionManager` with generation-guarded pump tasks, SQLite event persistence, and `broadcast` streams.
  - Tauri v2 `ipc::Channel` streaming with subscribe-before-history and lag recovery.
- **Frontend (`apps/desktop/src`)**:
  - React 19 + TypeScript + Vite.
  - `chatState.ts` pure reducer (176 lines) with Vitest unit tests (`6/6` passing) and clean `npm run build`.

## 2. Ratings

| Dimension | Rating | Assessment |
| :--- | :--- | :--- |
| **Architecture & Modularity** | **9 / 10** | Crisp separation of concerns across crates (`core` -> `store` -> `adapters`/`agentloop` -> `orchestrator` -> `src-tauri` -> `src`). No circular dependencies or leaky provider-specific types in the UI/store. |
| **Optimization** | **8.5 / 10** | Good performance fundamentals: SQLite WAL + `synchronous = NORMAL`, 16 ms batched `Channel` streaming, ephemeral `delta: true` events never hitting disk, concurrent provider probes, and O(1) `seq` deduplication. |
| **AI Slop** | **9 / 10 (Very Low Slop)** | Code is concise, idiomatic, and purposeful. Comments explain *why* (e.g., generation numbers in `sessions.rs`, `seq` invariants in `chatState.ts`) rather than narrating obvious syntax. No gratuitous wrapper layers or dead boilerplate. |

## 3. Current Verification Status
- **Frontend**: `npm test` (`6 passed`) and `npm run build` (`tsc && vite build`) **passed**.
- **Rust Workspace**: `cargo test --workspace` **blocked locally** by Windows Smart App Control (`os error 4551` on `proc-macro2` / `serde_core` build scripts).

## 4. Recommended Next Steps
1. **Unblock Rust Verification**: Disable Windows Smart App Control for local dev builds or run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` inside WSL/Docker.
2. **Complete M2 Frontend Integration (`apps/desktop/src`)**: Wire up the remaining M2 backend capabilities (Codex, ACP Gemini/Kimi, OpenAI-compatible endpoint settings/keyring UI, and unmanaged PTY terminal tabs) in `App.tsx`, `TaskView.tsx`, `Settings.tsx`, and `Terminal.tsx`.
