import type { Message, MessageUpdate, Part } from './protocol';

/** Validate the entire publication before installing any of it. JS offsets are UTF-16 units. */
export function updateMessage(message: Message, update: MessageUpdate): Message {
  if (message.id !== update.message_id || message.session_id !== update.session_id)
    throw new Error('消息增量归属不符');
  const parts = new Map(message.parts.map((part) => [part.id, part]));
  const mutable = (id: string): Part => {
    const part = parts.get(id);
    if (!part || part.durability !== 'temporary') throw new Error('临时内容基线不符');
    return part;
  };
  for (const operation of update.operations) {
    if ('part_id' in operation && !parts.has(operation.part_id)) continue;
    switch (operation.kind) {
      case 'insert':
        if (parts.has(operation.part.id) || operation.part.durability !== 'temporary')
          throw new Error('重复的内容身份');
        parts.set(operation.part.id, operation.part);
        break;
      case 'replace': {
        const old = mutable(operation.part.id).body,
          next = operation.part.body;
        if (operation.part.durability !== 'temporary') throw new Error('替换不能确认内容');
        if (old.kind !== next.kind || (old.kind === 'reasoning' && old.finished))
          throw new Error('内容阶段不符');
        if (
          old.kind === 'tool' &&
          next.kind === 'tool' &&
          (old.name !== next.name || old.call_id !== next.call_id || old.progress.kind !== 'preparing')
        )
          throw new Error('工具阶段不符');
        parts.set(operation.part.id, operation.part);
        break;
      }
      case 'append': {
        const part = mutable(operation.part_id),
          body = part.body;
        if (!Number.isSafeInteger(operation.offset) || operation.offset < 0)
          throw new Error('无效的文本位置');
        if (body.kind === 'text' || body.kind === 'reasoning') {
          if (body.kind === 'reasoning' && body.finished) throw new Error('思考已经结束');
          if (body.text.length !== operation.offset) throw new Error('文本位置不符');
          parts.set(part.id, { ...part, body: { ...body, text: body.text + operation.text } });
        } else throw new Error('内容不能追加文本');
        break;
      }
      case 'start_tool': {
        const part = mutable(operation.part_id),
          body = part.body;
        if (body.kind !== 'tool' || body.progress.kind !== 'preparing') throw new Error('工具阶段不符');
        parts.set(part.id, {
          ...part,
          body: { ...body, progress: { kind: 'running', preview: operation.preview } },
        });
        break;
      }
      case 'finish_tool': {
        const part = mutable(operation.part_id),
          body = part.body;
        if (body.kind !== 'tool' || body.progress.kind !== 'running') throw new Error('工具阶段不符');
        parts.set(part.id, {
          ...part,
          body: {
            ...body,
            progress: {
              kind: 'finished',
              preview: operation.preview,
              result: operation.result,
            },
          },
        });
        break;
      }
      case 'finish_reasoning': {
        const part = mutable(operation.part_id),
          body = part.body;
        if (body.kind !== 'reasoning' || body.finished) throw new Error('思考阶段不符');
        parts.set(part.id, {
          ...part,
          body: { ...body, elapsed_seconds: operation.elapsed_seconds, finished: true },
        });
        break;
      }
      case 'confirm':
        for (const id of operation.part_ids) {
          if (!parts.has(id)) continue;
          const part = mutable(id);
          if (part.body.kind === 'tool' && part.body.progress.kind !== 'finished')
            throw new Error('工具尚未完成');
          parts.set(id, { ...part, durability: 'confirmed' });
        }
        break;
      case 'remove':
        for (const id of operation.part_ids) {
          if (!parts.has(id)) continue;
          mutable(id);
          parts.delete(id);
        }
        break;
    }
  }
  for (const part of update.parts) {
    const old = parts.get(part.id);
    parts.set(part.id, old?.durability === 'confirmed' && part.durability === 'confirmed' ? old : part);
  }
  const state = update.state;
  if (state && state.role !== message.role) throw new Error('消息类型不符');
  if (
    message.execution?.kind === 'finished' &&
    state &&
    state.role !== 'user' &&
    state.execution.kind === 'running'
  )
    throw new Error('执行终态不能回退');
  return {
    ...message,
    ...(state ?? {}),
    overview: update.overview ?? message.overview,
    parts: [...parts.values()].sort((a, b) => a.position - b.position),
  };
}
