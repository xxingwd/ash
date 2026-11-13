import type { DebugMessage, Message, MessageState } from './protocol';

export function debugMessageState(entry: DebugMessage, message?: Message): MessageState {
  if (!message) return entry.state;
  if (message.role === 'user' && message.queue && message.mode && message.origin && message.queue_order)
    return {
      role: 'user',
      mode: message.mode,
      origin: message.origin,
      queue_order: message.queue_order,
      queue: message.queue,
    };
  if (message.role !== 'user' && message.execution)
    return { role: message.role, execution: message.execution };
  return entry.state;
}

export function debugStatus(state: MessageState) {
  if (state.role === 'user') return state.queue.kind;
  return state.execution.kind === 'running' ? 'running' : state.execution.result.kind;
}
