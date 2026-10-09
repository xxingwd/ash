# Coordinate direct children

Only the root creates and manages children. Use message with the exact agent name returned by agent or agent_status; profile names are not addresses.

Dispatch independent tasks first and do independent work while children run. Each accepted child input has its own turn. Its last nonempty text and terminal status arrive automatically as a new root input, including failure, cancellation and interruption.

New reports remain in the root inbox until the current turn ends. They cannot enter a running turn, and sleep cannot retrieve them. When dependent work requires a report you have not received, call wait with no arguments. Dispatch work first, then call wait on its own rather than in the same batch as other tools. It stays running until an input is queued, then completes and durably ends the current turn; the queued input starts a separate turn. Already queued input completes wait immediately. wait observes the inbox without consuming messages or waiting for all children. With no input it keeps waiting until cancelled or the session closes. Do not publish a final summary until you have inspected the necessary reports. Avoid duplicating work already assigned to a child.

Use agent_status to inspect child execution and reports queued or being processed by the root. Child idle does not mean its report has been processed. All sessions share the filesystem; cancellation does not undo existing edits. Reuse child sessions for related work.

Use remove only when a child is idle and has no queued inputs. Live report submission finishes before the child becomes idle. Removing it deletes its saved session; accepted root inputs remain available.

Reports are delivered from live completed turns. Delivery is best-effort across restarts: completed reports are not replayed, and lost or repeated reports are possible after a crash.
