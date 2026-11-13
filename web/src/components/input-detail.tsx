import { createMemo, createSignal, For, onCleanup, Show, type JSX } from 'solid-js';
import { useNavigate } from '@solidjs/router';
import { Button } from '@kobalte/core/button';
import { facts, agents, messages } from '../store';
import { subscriptions } from '../subscriptions';
import { sessionPath } from '../navigation';
import { Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import type { InputMode, InputOrigin, Part, PartBody } from '../protocol';
import { channelOrigin, sourceFallback, sourceSessionId } from '../message-parts';
import { createImagePreview } from './image-preview';
import styles from './input-detail.module.css';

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
          <div class="read-error" role="alert">
            {error()}{' '}
            <Button class="text-button" onClick={load}>
              重试读取
            </Button>
          </div>
        </Show>
      }
    >
      <div class="conversation-step user-step" data-step="input" data-input={props.messageId}>
        <div class="step-content">
          <UserMessageBody
            origin={message()?.origin ?? null}
            mode={message()?.mode ?? null}
            parts={message()?.parts ?? []}
          />
        </div>
      </div>
    </Show>
  );
}

export function InputLead(props: { origin: InputOrigin | null; mode: InputMode | null; inline?: boolean }) {
  const sessionId = () => sourceSessionId(props.origin);
  const channel = () => channelOrigin(props.origin);
  const steer = () => !sessionId() && props.origin?.kind === 'user' && props.mode === 'steer';
  return (
    <Show
      when={sessionId()}
      fallback={
        <Show
          when={channel()}
          fallback={
            <Show when={steer()}>
              <span class={`input-tag ${styles.tag}`} classList={{ [styles.inline]: props.inline }}>
                补充{' '}
              </span>
            </Show>
          }
        >
          {(origin) => (
            <span
              class={`input-tag input-channel ${styles.tag} ${styles.channel}`}
              classList={{ [styles.inline]: props.inline }}
              title={`频道 ${origin().channel_id}`}
            >
              外部 · {origin().sender}{' '}
            </span>
          )}
        </Show>
      }
    >
      {(id) => (
        <>
          <SourceLink sessionId={id()} fallback={sourceFallback(props.origin)} inline={props.inline} />{' '}
        </>
      )}
    </Show>
  );
}
export function SourceLink(props: { sessionId: string; fallback: string; inline?: boolean }) {
  const navigate = useNavigate();
  const name = () => {
    agents.version();
    return facts.sessions.get(props.sessionId)?.name || props.fallback;
  };
  const href = () => sessionPath(props.sessionId);
  return (
    <a
      class={`input-tag input-source ${styles.tag} ${styles.source}`}
      classList={{ [styles.inline]: props.inline }}
      href={href()}
      onClick={(event) => {
        if (
          event.defaultPrevented ||
          event.button ||
          event.metaKey ||
          event.ctrlKey ||
          event.altKey ||
          event.shiftKey
        )
          return;
        event.preventDefault();
        navigate(href());
      }}
    >
      {name()}
    </a>
  );
}
export function UserMessageBody(props: {
  origin: InputOrigin | null;
  mode: InputMode | null;
  parts: readonly Part[];
}) {
  return (
    <ScrollArea class="input-body" data-image-gallery tabIndex={0} aria-label="输入消息">
      <For each={props.parts}>
        {(part, index) => (
          <InputPart
            part={part}
            lead={index() === 0 ? <InputLead origin={props.origin} mode={props.mode} /> : undefined}
          />
        )}
      </For>
    </ScrollArea>
  );
}
export function InputPart(props: { part: Part; lead?: JSX.Element }) {
  if (props.part.body.kind === 'image') {
    const preview = createImagePreview();
    const body = () => props.part.body as Extract<PartBody, { kind: 'image' }>;
    return (
      <>
        {props.lead}
        <img
          class={preview.class}
          onClick={preview.onClick}
          onKeyDown={preview.onKeyDown}
          alt={body().alt ?? '输入图片'}
          loading="lazy"
          referrerPolicy="no-referrer"
          src={body().url}
          data-image-preview
          tabIndex={0}
          role="button"
          aria-label={`预览图片：${body().alt ?? '输入图片'}`}
        />
      </>
    );
  }
  const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
  return (
    <div class="prose">
      {props.lead}
      {text()}
    </div>
  );
}
