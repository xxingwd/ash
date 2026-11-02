import { createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { facts, messages } from '../store';
import { subscriptions } from '../subscriptions';
import { Spinner } from './icon';
import type { InputOrigin, Part, PartBody } from '../protocol';

export function InputDetail(props: { observed: string; sessionId: string; messageId: string }) {
  const demand = facts.reader();
  demand.use(props.sessionId, [props.messageId]);
  let disposed = false;
  onCleanup(() => {
    disposed = true;
    demand.release();
  });
  const [state, setState] = createSignal<'loading' | 'loaded' | 'failed'>('loading');
  const [error, setError] = createSignal('');
  const load = () => {
    setState('loading');
    void subscriptions
      .detail(props.observed, props.sessionId, props.messageId)
      .then(() => {
        if (!disposed) setState('loaded');
      })
      .catch((error) => {
        if (!disposed) {
          setError(String(error));
          setState('failed');
        }
      });
  };
  load();
  const message = createMemo(() => {
    messages.version();
    return facts.messages.get(props.messageId);
  });
  return (
    <Show
      when={state() === 'loaded'}
      fallback={
        <Show when={state() === 'failed'} fallback={<Spinner />}>
          <p class="resource-error">{error()}</p>
          <Button class="secondary-button" onClick={load}>
            重试读取
          </Button>
        </Show>
      }
    >
      <div data-input={props.messageId}>
        <Show when={message()?.origin}>
          {(origin) => <div class="process-label">{originLabel(origin())}</div>}
        </Show>
        <For each={message()?.parts}>{(part) => <InputPart part={part} />}</For>
      </div>
    </Show>
  );
}

export function InputPart(props: { part: Part }) {
  if (props.part.body.kind === 'image') {
    const body = () => props.part.body as Extract<PartBody, { kind: 'image' }>;
    return <img alt={body().alt ?? '输入图片'} loading="lazy" src={body().url} />;
  }
  const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
  return <div class="prose">{text()}</div>;
}

export function originLabel(origin: InputOrigin): string {
  switch (origin.kind) {
    case 'user':
      return '用户输入';
    case 'agent':
      return 'Agent 消息';
    case 'agent_finished':
      return 'Agent 完成通知';
    case 'request_cancelled':
      return '请求取消通知';
  }
}
