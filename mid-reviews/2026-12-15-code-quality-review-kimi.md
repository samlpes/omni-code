# Omni-Code Mid-Review: Implementation, Optimization, and Code Quality

**Review date:** 2026-12-15  
**Scope:** Static review of the Rust engine, adapters, API agent loop, persistence, Tauri IPC, React UI, tests, documentation, Git state, and available CI status. No source files were changed and local test suites were not executed during the read-only review.

## Verdict

Omni-Code is a coherent, genuinely implemented MVP with several good design decisions. It is not yet highly optimized or production-hardened, and the review found several substantive correctness and security issues.

| Area | Rating | Assessment |
|---|---:|---|
| M0–M2 feature completeness | 8/10 | Most advertised functionality exists in code |
| Architecture and maintainability | 8/10 | Clear boundaries, reusable protocols, useful tests |
| Optimization | 6/10 | Good streaming basics; long sessions will scale poorly |
| Reliability and security | 5/10 | Several important edge cases need fixing |
| Overall code quality | 7/10 | Solid foundation, unfinished hardening |
| AI-slop level | 2–3/10 | Low; 10 means severe generated boilerplate/incoherence |

## What Has Been Done

The implementation supports the claim that M0–M2 are mostly complete:

- Rust workspace, domain model, SQLite migrations, and persistence
- Claude streaming, resumable sessions, interruption, tool rendering, and usage
- Codex adapter and shared Gemini/Kimi ACP client
- OpenAI-compatible API agent with file/search/edit/shell tools and approvals
- Provider detection, endpoint settings, and OS-keyring credentials
- Raw PTY terminals with an unmanaged warning
- React session/task UI and typed Tauri IPC
- Approximately 34 Rust tests and 6 frontend reducer tests, including fixture replay and mock-server integration tests

M3–M7 remain roadmap items: worktrees, unified policy, routing, memory/MCP, advanced orchestration, and packaging.

## What Is Well Engineered

- **The normalized `AgentEvent` contract is a strong foundation.** Provider-specific protocols stay out of the UI and database (`crates/omni-core/src/event.rs:11`).
- **Streaming avoids database flooding.** Ephemeral deltas are broadcast but only completed events are persisted (`crates/omni-orchestrator/src/sessions.rs:343`).
- **IPC is batched approximately every 16 ms**, with bounded batches and lag recovery (`apps/desktop/src-tauri/src/sessions.rs:22`).
- **The ACP implementation is shared between Gemini and Kimi**, rather than duplicated.
- **The chat reducer is pure and tested**, making streaming behavior easier to reason about.
- **Some resource limits are already present:** bounded event channels, stderr tails, search results, terminal scrollback, and lazy-loaded xterm.js.
- **Error handling is generally structured.** No `unsafe` blocks or widespread production `unwrap()` usage were found.
- Comments usually explain real protocol constraints and lifecycle decisions. There is little gratuitous abstraction or copy-pasted provider code.

## Important Problems

### 1. File-tool confinement can be bypassed through symlinks

`resolve()` only normalizes paths lexically and checks `starts_with(root)` (`crates/omni-agentloop/src/tools.rs:189`). File operations then follow the resulting path without canonicalizing symlinks.

For example, if `project/link` points outside the project, `read_file("link/secret")` passes the check and reads outside the root. Writes have the same problem (`crates/omni-agentloop/src/tools.rs:337`).

**This is the highest-priority issue**, especially because read tools require no approval.

### 2. Live events can be dropped if persistence and broadcast reorder them

`Shared::record` appends an event, releases the SQLite lock, and only then broadcasts it (`crates/omni-orchestrator/src/sessions.rs:343`). Two concurrent callers can therefore obtain sequence numbers in one order and broadcast in the opposite order.

Both consumers discard every event whose sequence is below the highest seen:

- `apps/desktop/src-tauri/src/sessions.rs:134`
- `apps/desktop/src/chatState.ts:59`

So if sequence 11 arrives before sequence 10, sequence 10 is discarded from the live view. Persistence failures are also only logged; the event is broadcast with `seq: None`, making it look ephemeral.

### 3. Output limits do not bound memory consumption

- `read_file` reads the entire file before applying its line limit (`crates/omni-agentloop/src/tools.rs:232`).
- `run_shell` uses `cmd.output()`, buffering all stdout and stderr before truncating the displayed result (`crates/omni-agentloop/src/tools.rs:416`).
- CLI protocol readers accept arbitrarily long JSON lines.
- The frontend clips large tool output only after it has already been stored, transmitted, and rendered.

A noisy command or very large file can therefore consume substantial memory despite the apparent output limits.

### 4. Long conversations are not optimized

- Every API tool round clones the complete message history (`crates/omni-agentloop/src/lib.rs:243`).
- Resume rebuilds the entire stored event history without a token budget or compaction.
- Chat rendering maps over every item on each streaming update, with no virtualization (`apps/desktop/src/Chat.tsx:68`).
- Tool-result lookup and approval scans are linear in transcript size.
- Session broadcast senders and ACP tool entries remain in maps without cleanup.

This is acceptable for short MVP sessions, but long transcripts and 50-round API turns will become expensive and eventually exceed provider context limits.

### 5. Status handling is inaccurate with queues and multiple sessions

- Any session receiving `Done` marks its whole task `AwaitingReview`, even if another session for that task is still running (`crates/omni-orchestrator/src/sessions.rs:383`).
- The chat reducer tracks only one `busy` boolean. A queued follow-up is marked busy by its `User` event, but the first turn’s `Done` clears it even when another queued turn remains (`apps/desktop/src/chatState.ts:112`).

The UI supports multiple sessions and queued follow-ups, so these cases need explicit coverage.

### 6. A few UI claims are ahead of the implementation

- The task form offers **Git worktree**, but session launch rejects it (`apps/desktop/src/App.tsx:305`, `crates/omni-orchestrator/src/sessions.rs:127`).
- A missing provider is labeled **“Auto (routing)”**, while the engine actually defaults directly to Claude Code (`apps/desktop/src/api.ts:270`, `crates/omni-orchestrator/src/sessions.rs:132`).
- `docs/PLAN.md` still opens by saying the repository is empty.

These are the clearest examples of residual AI-style optimistic scaffolding.

## Test and CI Assessment

The tests are meaningful rather than decorative: recorded Claude/Kimi streams, parser behavior, approvals, interruption, history reconstruction, API tool rounds, persistence, and frontend reduction are covered.

The main gaps are:

- Full fake-agent lifecycle tests are **Unix-only**, leaving Windows process behavior under-tested.
- Codex uses a hand-written fixture and still needs validation against a real Codex stream.
- No tests cover symlink escapes, out-of-order sequence delivery, concurrent sessions, or queued busy state.
- There are no browser/UI interaction or performance tests.
- **The only GitHub Actions run found failed** (`49143820461`, 2026-12-13). The failure status was confirmed, but the failing step was not determined. Local suites were not executed during the read-only review.

## Recommended Priority Order

1. Make file access symlink-safe and add regression tests.
2. Guarantee ordered, reliable event delivery and surface persistence failures.
3. Bound process output and file reads at the source.
4. Correct task/session/queue status tracking with concurrent work.
5. Add Windows lifecycle coverage and validate Codex against a real recording.
6. Virtualize long transcripts and add incremental history/context management.
7. Align unsupported UI options and stale documentation with actual behavior.

## Bottom Line

This is a good MVP foundation with low AI-slop content, particularly in its protocol adapters, event model, and tests. The next quality pass should prioritize symlink-safe file access, ordered/reliable event delivery, bounded resource usage, and multi-session correctness before adding more roadmap features. Optimization work should then focus on transcript virtualization, incremental history handling, and context compaction.
