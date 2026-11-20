import { createMemo, createSignal, For, onCleanup, Show, type JSX } from 'solid-js';
import { useNavigate } from '@solidjs/router';
import { Button } from '@kobalte/core/button';
import { facts, agents, conversation, itemContent } from '../store';
import { subscriptions } from '../subscriptions';
import { sessionPath } from '../navigation';
import { Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import type {
  InputMode,
  MessageContentView,
  MessageSource,
  MessageSourcePreview,
  Reference,
  ReferencePreview,
} from '../protocol';
import { createImagePreview } from './image-preview';
import styles from './input-detail.module.css';

function sourceSession(reference: Reference | ReferencePreview): string {
  switch (reference.kind) {
    case 'item':
    case 'turn':
    case 'invocation':
      return reference.target.session_id;
    case 'slice':
    case 'selection':
      return reference.session_id;
  }
}
export function sourceId(source: MessageSource | MessageSourcePreview | null): string | null {
  if (source?.kind === 'agent') return sourceSession(source.source);
  if (source?.kind === 'agent_finished') return source.execution.session_id;
  if (source?.kind === 'request_cancelled') return sourceSession(source.request);
  return null;
}
function imageUrl(sessionId: string, itemId: string, index: number) {
  const query = new URLSearchParams({ session_id: sessionId, item_id: itemId, content_index: String(index) });
  return `/api/session/attachment?${query}`;
}

export function InputDetail(props: { observed: string; sessionId: string; itemId: string }) {
  const demand = facts.reader();
  demand.use(props.sessionId, [props.itemId]);
  let disposed = false;
  const lease = subscriptions.retainDetail(props.observed, props.sessionId, props.itemId);
  onCleanup(() => {
    disposed = true;
    demand.release();
    lease.release();
  });
  const [state, setState] = createSignal<'loading' | 'loaded' | 'failed'>('loading');
  const [error, setError] = createSignal('');
  const load = () => {
    setState('loading');
    void lease
      .load()
      .then(() => {
        if (!disposed) setState('loaded');
      })
      .catch((failure) => {
        if (!disposed) {
          setError(String(failure));
          setState('failed');
        }
      });
  };
  load();
  const body = createMemo(() => {
    conversation.version();
    itemContent.version();
    const detail = facts.details.get(props.itemId)?.body;
    return detail?.kind === 'message' ? detail : undefined;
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
      <div class="conversation-step user-step" data-step="input" data-input={props.itemId}>
        <div class="step-content">
          <Show when={body()}>
            {(value) => (
              <UserMessageBody
                sessionId={props.sessionId}
                itemId={props.itemId}
                source={value().source}
                mode={value().submission?.original_mode ?? null}
                content={value().content}
              />
            )}
          </Show>
        </div>
      </div>
    </Show>
  );
}
export function InputLead(props: {
  source: MessageSource | MessageSourcePreview | null;
  mode: InputMode | null;
  inline?: boolean;
}) {
  const sessionId = () => sourceId(props.source);
  const channel = () => (props.source?.kind === 'channel' ? props.source : null);
  const steer = () => props.source?.kind === 'user' && props.mode === 'steer';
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
          <SourceLink sessionId={id()} fallback="Agent" inline={props.inline} />{' '}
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
  sessionId: string;
  itemId: string;
  source: MessageSource | MessageSourcePreview | null;
  mode: InputMode | null;
  content: readonly MessageContentView[];
  variant?: 'message' | 'process';
}) {
  const content = () => (
    <For each={props.content.map((_, index) => index)}>
      {(index) => (
        <InputPart
          sessionId={props.sessionId}
          itemId={props.itemId}
          content={props.content[index]}
          lead={index === 0 ? <InputLead source={props.source} mode={props.mode} /> : undefined}
        />
      )}
    </For>
  );
  return (
    <Show
      when={props.variant !== 'process'}
      fallback={
        <div class="input-body" data-image-gallery>
          {content()}
        </div>
      }
    >
      <ScrollArea
        class={`input-body ${styles.message}`}
        data-image-gallery
        tabIndex={0}
        aria-label="输入消息"
      >
        {content()}
      </ScrollArea>
    </Show>
  );
}
export function InputPart(props: {
  sessionId: string;
  itemId: string;
  content: MessageContentView;
  lead?: JSX.Element;
}) {
  if (props.content.kind === 'image') {
    const preview = createImagePreview();
    const content = () => props.content as Extract<MessageContentView, { kind: 'image' }>;
    return (
      <>
        {props.lead}
        <img
          class={preview.class}
          onClick={preview.onClick}
          onKeyDown={preview.onKeyDown}
          alt={content().alt ?? '输入图片'}
          loading="lazy"
          referrerPolicy="no-referrer"
          src={imageUrl(props.sessionId, props.itemId, content().content_index)}
          data-image-preview
          tabIndex={0}
          role="button"
          aria-label={`预览图片：${content().alt ?? '输入图片'}`}
        />
      </>
    );
  }
  return (
    <div class="prose">
      {props.lead}
      {props.content.text}
    </div>
  );
}
