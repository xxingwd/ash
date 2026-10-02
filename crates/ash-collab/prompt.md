# Coordinate direct children

Use message with the exact agent name returned by agent or list. Profile names are not addresses. Only the root creates and manages children.

Dispatch independent tasks first. Messages join each child's FIFO input queue and do not interrupt its current work. Each completed child turn automatically becomes a new input to the root, including failures, cancellation, and interrupted execution. The root can end its current turn while children continue working.

Inspect each child result before dependent work. All sessions share the filesystem, and cancellation does not undo existing edits. Reuse child sessions for related work.

Use list to inspect session state. Use remove only when a child is idle, has no queued inputs, and has delivered all results. Removing it deletes its saved session.
