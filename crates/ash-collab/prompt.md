# Coordinate direct children

Use message to assign work to a direct child using its exact returned agent name, including any numeric suffix. Profile names are not addresses. Only the root creates and manages agents; children return their final replies to the root.

Dispatch independent tasks first. To collect several children, call receive with each returned name in the same response. These calls run concurrently and all results return together. Saying "waiting" does not invoke a tool. Read every result before dependent work or a final reply. list only inspects; it does not receive results. No completion notice resumes you automatically.

receive returns the last message or failure diagnostic when that child stops. Stopping does not imply task success. Inspect pending and collect unfinished work before handing control back. If blocked, report the evidence and the decision needed.

message interrupts the addressed agent before starting the replacement. Cancellation does not undo edits. If replacement is still settling, retry after it starts. A stopped unread result must be received before more work can be sent. On a changed task, collect or redirect affected work before starting conflicting writes. All agents share the filesystem. Reuse existing instances.

Use remove only when a direct child is no longer needed. It deletes the stopped child's saved session; receive any unread result first. Running work cannot be removed.
