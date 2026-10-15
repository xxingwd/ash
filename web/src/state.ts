import type { Transcript, Baseline, SessionEvent, SessionInput, TurnResult, MessageFact } from './types';

export function createTranscript(): Transcript {
  return { turns: [], active: null, summary: null };
}

export function applyBaseline(state: Transcript, baseline: Pick<Baseline, 'turns' | 'summary' | 'active'>) {
  state.turns = baseline.turns;
  state.summary = baseline.summary;
  state.active = baseline.active
    ? {
        id: baseline.active.input.id,
        input: baseline.active.input.input,
        steps: baseline.active.steps,
        text: '',
        thought: '',
        tools: [],
        preview: null,
      }
    : null;
}

export function applySessionEvent(state: Transcript, event: SessionEvent) {
  if (event.kind === 'started') {
    state.active = {
      id: event.turn_id,
      input: event.input,
      steps: [],
      text: '',
      thought: '',
      tools: [],
      preview: null,
    };
    return;
  }
  if (event.kind === 'finished') {
    if (event.summary != null) {
      state.summary = event.summary;
      state.turns = [];
    }
    const index = state.turns.findIndex((turn) => turn.id === event.turn.id);
    if (index < 0) state.turns.push(event.turn);
    else state.turns[index] = event.turn;
    if (state.active?.id === event.turn.id) state.active = null;
    return;
  }
  if (state.active?.id !== event.turn_id) return;
  const active = state.active;
  switch (event.kind) {
    case 'text':
      active.text += event.text;
      if (event.text) active.preview = 'text';
      break;
    case 'thought':
      active.thought += event.text;
      if (event.text) active.preview = 'thought';
      break;
    case 'retrying':
      active.text = '';
      active.thought = '';
      active.tools = [];
      active.preview = null;
      break;
    case 'tool_started':
      active.tools.push({ id: event.id, name: event.name, arguments: event.arguments, result: null });
      active.preview = 'tool';
      break;
    case 'tool_finished': {
      const tool = active.tools.find((tool) => tool.id === event.id);
      if (tool) tool.result = event.result;
      break;
    }
    case 'step_committed':
      if (active.steps[event.index]) break;
      active.steps[event.index] = event.step;
      active.text = '';
      active.thought = '';
      active.tools = [];
      active.preview = null;
      break;
    case 'discarded':
      state.active = null;
      break;
  }
}

export function inputText(message: SessionInput) {
  if (message.source === 'system') return message.diagnostic;
  if (message.source === 'child_result') return message.result.text;
  return (message.input?.content ?? [])
    .map((content) => {
      return 'Text' in content ? content.Text : '[图片]';
    })
    .join('\n');
}

export function senderName(message: SessionInput) {
  if (message.source === 'user') return '你';
  if (message.source === 'agent') return message.sender.name;
  if (message.source === 'system') return message.agent.name;
  return message.agent ?? 'Agent';
}

export function resultLabel(result: TurnResult) {
  if (typeof result === 'object') {
    if ('Failed' in result) return '执行失败';
    if ('Stopped' in result) return result.Stopped === 'MaxTokens' ? '输出截断' : '执行完成';
  }
  const labels = { Yielded: '已交出控制', Cancelled: '已取消', Interrupted: '已中断', Truncated: '输出截断' };
  return typeof result === 'string' ? (labels[result] ?? '已结束') : '已结束';
}

// Consumption is a committed tool fact, not inferred from an agent being idle.
export function messageFacts(state: Transcript): MessageFact[] {
  const turns = [...state.turns, ...(state.active ? [state.active] : [])];
  return turns.flatMap((turn) => [
    { id: turn.id, message: turn.input, status: turn.result ? resultLabel(turn.result) : '执行中' },
    ...turn.steps.flatMap((step, index) =>
      (step?.items ?? []).flatMap((item) => {
        const call = 'ToolCall' in item ? item.ToolCall : undefined;
        return (
          call?.result && 'Ok' in call.result && typeof call.result.Ok !== 'string'
            ? (call.result.Ok.messages ?? [])
            : []
        ).map((message, messageIndex) => ({
          id: `${turn.id}:${index}:${call!.id}:${messageIndex}`,
          message,
          status: '已消费',
          tool: call!.name,
        }));
      }),
    ),
  ]);
}
