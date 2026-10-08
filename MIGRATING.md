# Rust API migration

This update changes two Rust API contracts. JSON state strings and existing session journals remain compatible.

| Previous API | Current API | Migration |
| --- | --- | --- |
| `ash_core::repository::{project_directories, read_instruction}` | `ash_agent::repository::{project_directories, read_instruction}` | Add an `ash-agent` dependency and change the import. Filesystem discovery belongs to the agent layer; `RepositoryInstruction` remains in `ash-core`. Function signatures and path resolution are unchanged. |
| `AgentInfo.state: &'static str` | `AgentInfo.state: ash_collab::api::AgentState` | Replace string comparisons and literals with enum variants, such as `AgentState::Idle`. Serialized values remain `unavailable`, `idle`, `running`, `cancelling`, `compacting`, `closing`, and `closed`. |

`Agent::configure` continues to reload environment and repository instructions and can return filesystem errors. Existing initializers need no change. It remains synchronous; use the new `Runtime::start_async` when starting a root session from async code. Async resume, fork, and child creation run initialization on blocking workers; initializers must not depend on executing on the caller's async thread. `Runtime::start` and `start_at` remain available with their existing synchronous initialization behavior.

Compaction now retains model-reported usage when a summary is rejected or cancelled. Manual compaction may therefore append a usage record without a checkpoint; all-zero usage is omitted. Token totals and generation time survive reopening. Consumers must not interpret the number of usage records as the number of model calls.

`webfetch` preserves unfamiliar result layouts, featured answers, and reference links alongside recognized search results. Related-query text may appear in the returned Markdown. Navigation, footer, and image elements are omitted only when a recognized search result is present; ordinary pages and wholly unfamiliar search layouts keep their existing conversion behavior.
