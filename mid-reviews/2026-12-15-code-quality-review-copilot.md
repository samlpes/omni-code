# Codebase Quality Review

## Verdict

The codebase is reasonably optimized and does not strongly look like AI slop.
Its crate boundaries, provider abstraction, streaming model, persistence model,
and test structure are clear and disciplined. It is not yet production-ready
because of several correctness gaps in filesystem confinement and session
lifecycle handling.

## Findings

### High: API file tools can escape the project root through symlinks

**Location:** `crates/omni-agentloop/src/tools.rs:190-209`

The `resolve()` helper performs lexical normalization but does not canonicalize
existing paths or reject symlinks or junctions. A project-local symlink such as
`src/link -> C:\outside` can pass the root check, allowing `read_file`,
`write_file`, and `edit_file` to access paths outside the project root.

The existing confinement test does not cover symlinks.

**Recommended fix:** Canonicalize the project root and resolved target, then
require the resolved target to remain under the canonical root. Also verify
parent directories before creating files and re-check immediately before write
operations to reduce symlink races.

### High: Project deletion leaves live agent processes running

**Location:** `apps/desktop/src-tauri/src/commands.rs:69-71`

`remove_project` deletes the project directly from SQLite. The cascade removes
its tasks and sessions, but it does not stop live adapters associated with those
sessions. Processes can continue emitting events for session IDs that no longer
exist.

**Recommended fix:** Stop and await all live sessions belonging to the project
before deleting it, or reject project removal while sessions are running.

### Medium: Missing Codex binary leaves a session permanently live

**Location:** `crates/omni-adapters/src/codex/mod.rs:100-110`

Preflight checks do not cover bare executable names. If `codex` is missing from
`PATH`, `start()` can return successfully and the later process spawn emits an
error and `Done` without emitting `Exited`.

**Recommended fix:** Probe every executable before returning an `AgentSession`,
including bare names, or emit `Exited { code: None }` in the spawn-error branch
and terminate the drive task.

## Strengths

- Ephemeral text and thinking deltas are not persisted.
- Tauri session and terminal streams are batched and deduplicated.
- SQLite events use per-session sequence numbers.
- Provider-native details remain inside adapter implementations.
- Adapter fixtures and fake lifecycle tests avoid requiring real providers.
- API loop tests use local mock servers and temporary directories.
- Shared types and normalized `AgentEvent` values keep provider boundaries clear.

## Overall Assessment

**Optimization:** Generally sound, with bounded streaming, batch coalescing,
and ephemeral deltas avoiding unnecessary database writes.

**Maintainability:** The crate boundaries are reasonably clear and the
implementation is concise. The main maintainability risk is lifecycle and error
invariants being scattered across adapters and the orchestrator rather than
centralized.
