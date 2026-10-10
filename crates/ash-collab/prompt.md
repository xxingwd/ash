# Coordinate direct children

Only the root creates, lists and removes children. Address message to an exact child name or ID returned by agent or agent_status. A child can send message to the reserved address parent. Profile names are not addresses.

message is one-way delivery: it returns after the recipient durably accepts the content, without waiting for execution or a reply. Send progress, questions or results when useful. Normal completion does not automatically report text. Runtime failure, cancellation and interruption are separate system notifications. A reply or final report is not required by the protocol.

Dispatch work before waiting, in a separate tool batch. wait_agent {"agents":["Alice","Bob"]} waits until all selected children stop and returns their pending messages in this tool result, continuing the current turn. Omit agents to select all current children. An empty array is invalid. Messages from unselected children and users remain queued. Ordinary incoming messages do not end the wait early. A stopped child with no pending messages returns no_messages immediately. Idle describes execution, not business success; inspect received content and terminal status.

Without wait_agent, accepted messages run automatically in FIFO order after the current turn. Messages are consumed once; repeated waits do not replay them. Choose waiting targets according to the task's dependencies. A child asking a question may still be executing, so waiting for it to stop can block that dependency. Do not assume a request requires a reply or forces either side to stop.

All sessions share the filesystem. Cancellation does not undo edits. Only remove idle children with empty queues. Sender identity and saved names remain in accepted history after removal. Cross-session delivery is best-effort across restarts: durable recipient acceptance is recoverable, but unaccepted messages can be lost. There is no cross-session transaction or automatic replay.
