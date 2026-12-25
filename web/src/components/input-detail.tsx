import { For, Show, type JSX } from 'solid-js';
import { useNavigate } from '@solidjs/router';
import { Collapsible } from '@kobalte/core/collapsible';
import { agentSourceSessionId } from '../session-state';
import { sessionPath } from '../navigation';
import type { SessionMessage } from '../session-wire';
import type { InputMode, MessageContentView } from '../protocol';
import { prepareDisclosure, revealProcessExpansion } from '../reading';
import { ScrollArea } from './scroll-area';
import { createImagePreview } from './image-preview';
import { DetailContent } from './detail-content';
import { Icon } from './icon';
import styles from './input-detail.module.css';

type LeadSource = SessionMessage['source'] | null;
function completionLabel(source: LeadSource, compact = false): string | undefined {
  if (source?.kind !== 'agent_finished') return;
  switch (source.result.kind) {
    case 'stopped':
      if (source.result.reason === 'max_tokens') return '达到输出上限';
      return compact ? undefined : '已完成';
    case 'cancelled':
      return '已取消';
    case 'interrupted':
      return '已中断';
    case 'failed':
      return '失败';
  }
}
function imageUrl(sessionId: string, itemId: string, index: number) {
  const query = new URLSearchParams({ session_id: sessionId, item_id: itemId, content_index: String(index) });
  return `/api/session/attachment?${query}`;
}

export function InputLead(props: {
  source: LeadSource;
  agentName?: (id: string) => string | undefined;
  mode: InputMode | null;
  inline?: boolean;
  transcript?: boolean;
}) {
  const sessionId = () => agentSourceSessionId(props.source);
  const label = () => {
    switch (props.source?.kind) {
      case 'plugin':
        return '自动续跑';
      case 'script':
        return '脚本';
      case 'command_finished':
        return '命令结束';
      case 'scheduled_task':
        return '定时任务';
      case 'user':
        return props.mode === 'steer' ? '补充' : null;
      default:
        return null;
    }
  };
  return (
    <Show
      when={sessionId()}
      fallback={
        <Show when={label()}>
          {(text) => (
            <span class={`input-tag ${styles.tag}`} classList={{ [styles.inline]: props.inline }}>
              {text()}{' '}
            </span>
          )}
        </Show>
      }
    >
      {(id) => (
        <>
          <SourceLink
            sessionId={id()}
            fallback="Agent"
            inline={props.inline}
            quiet={props.transcript}
            name={props.agentName ? () => props.agentName?.(id()) : undefined}
          />{' '}
          <Show when={completionLabel(props.source)}>
            {(text) => (
              <span class={`input-tag ${styles.tag}`} classList={{ [styles.inline]: props.inline }}>
                {text()}{' '}
              </span>
            )}
          </Show>
        </>
      )}
    </Show>
  );
}
export function SourceLink(props: {
  sessionId: string;
  fallback: string;
  inline?: boolean;
  quiet?: boolean;
  compact?: boolean;
  name?: () => string | undefined;
}) {
  const navigate = useNavigate();
  const name = () => props.name?.() || props.fallback;
  const href = () => sessionPath(props.sessionId);
  return (
    <a
      class={`input-tag input-source ${styles.tag} ${styles.source}`}
      classList={{
        [styles.inline]: props.inline,
        [styles.highlight]: !props.quiet,
        [styles.quiet]: props.quiet,
        [styles.compactSource]: props.compact,
      }}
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
function collaborationExcerpt(content: readonly MessageContentView[]) {
  const text = content.find((part) => part.kind === 'text' && (part.text.trim() || part.truncated));
  if (text?.kind === 'text') {
    const [first, ...rest] = text.text.trim().split(/\r\n?|\n/u);
    const chars = Array.from(first.trim());
    if (chars.length)
      return chars.slice(0, 72).join('') + (chars.length > 72 || rest.length || text.truncated ? '…' : '');
  }
  return content.some((part) => part.kind === 'image') ? '图片' : '协作消息';
}

export function CollaborationMessage(props: {
  sender: string;
  senderName?: () => string | undefined;
  preview: readonly MessageContentView[];
  source: LeadSource;
  open: boolean;
  setOpen: (value: boolean) => void;
  children: JSX.Element;
}) {
  let root!: HTMLDivElement;
  const excerpt = () => collaborationExcerpt(props.preview);
  return (
    <Collapsible
      ref={root}
      open={props.open}
      onOpenChange={(open) => {
        prepareDisclosure(root, open);
        props.setOpen(open);
        if (open) revealProcessExpansion(root);
      }}
    >
      <div class={styles.collaboration}>
        <SourceLink sessionId={props.sender} fallback="Agent" quiet compact name={props.senderName} />
        <span class={styles.separator} aria-hidden="true">
          ·
        </span>
        <Show when={completionLabel(props.source, true)}>
          {(label) => <span class={styles.tag}>{label()}</span>}
        </Show>
        <Collapsible.Trigger class={styles.previewTrigger}>
          <span class={styles.excerpt}>{excerpt()}</span>
          <Icon name="chevron" class={styles.chevron} />
        </Collapsible.Trigger>
      </div>
      <DetailContent bodyClass={styles.collaborationDetail}>{props.children}</DetailContent>
    </Collapsible>
  );
}

type InputBodyProps = {
  sessionId: string;
  itemId: string;
  source?: LeadSource;
  agentName?: (id: string) => string | undefined;
  mode?: InputMode | null;
  content: readonly MessageContentView[];
};

export function UserMessageBubble(
  props: InputBodyProps & {
    scroll: 'self' | 'parent';
    feedback?: JSX.Element;
    reading: Map<string, { top: number }>;
  },
) {
  return (
    <div class={styles.bubble}>
      <InputBody {...props} class={styles.bubbleBody} />
      <div class={styles.bubbleFeedback}>{props.feedback}</div>
    </div>
  );
}

export function InputBody(
  props: InputBodyProps & {
    scroll?: 'self' | 'parent';
    class?: string;
    reading: Map<string, { top: number }>;
  },
) {
  const positions = props.reading;
  const position = positions.get(props.itemId) ?? { top: 0 };
  positions.set(props.itemId, position);
  const bodyClass = () => `input-body ${styles.inputBody}${props.class ? ` ${props.class}` : ''}`;
  const content = () => (
    <For each={props.content.map((_, index) => index)}>
      {(index) => (
        <InputPart
          sessionId={props.sessionId}
          itemId={props.itemId}
          content={props.content[index]}
          lead={
            index === 0 && props.source ? (
              <InputLead
                source={props.source}
                mode={props.mode ?? null}
                agentName={props.agentName}
                transcript
              />
            ) : undefined
          }
        />
      )}
    </For>
  );
  return (
    <Show
      when={props.scroll === 'self'}
      fallback={
        <div class={bodyClass()} data-image-gallery>
          {content()}
        </div>
      }
    >
      <ScrollArea
        class={`${bodyClass()} ${styles.scrollBody}`}
        position={position}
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
