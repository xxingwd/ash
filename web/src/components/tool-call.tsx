import { createMemo, createSignal, For, onCleanup, Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { useNavigate } from '@solidjs/router';
import type { ItemOverview } from '../protocol';
import { agents, facts } from '../store';
import { createItemDetail } from '../item-detail';
import { subscriptions } from '../subscriptions';
import { useWorkspace } from '../workspace-context';
import { editsOf, inspect } from '../inspector';
import { sessionPath } from '../navigation';
import { displayToolName, toolResourceText, toolResult } from '../tool-display';
import { prepareDisclosure, revealProcessExpansion } from '../reading';
import { actions } from '../actions';
import { DetailContent } from './detail-content';
import { InputPart } from './input-detail';
import { Markdown } from './markdown';
import { IconButton } from './icon-button';
import { Icon, Spinner } from './icon';
import styles from './tool-call.module.css';

/** Tool headers use public previews; arguments and results are leased only on demand. */
export function ToolDetail(props: {
  observed: string;
  sessionId: string;
  item: ItemOverview;
  directory?: string;
  expanded: Set<string>;
  visible: boolean;
}) {
  const workspace = useWorkspace();
  const navigate = useNavigate();
  const [open, setOpen] = createSignal(props.expanded.has(props.item.id));
  const [inspectionError, setInspectionError] = createSignal('');
  let card!: HTMLDivElement;
  let alive = true;
  onCleanup(() => {
    alive = false;
  });
  const body = () => {
    const value = props.item.body;
    return value.kind === 'tool' ? value : undefined;
  };
  const read = createItemDetail({
    observed: props.observed,
    sessionId: props.sessionId,
    itemId: props.item.id,
    needed: () => open() && props.visible,
  });
  const detail = createMemo(() => {
    const value = read.body();
    return value?.kind === 'tool' ? value : undefined;
  });
  const result = createMemo(() => {
    const value = detail()?.result;
    return value === undefined || value === null ? undefined : toolResult(value);
  });
  const resource = () => body()?.resource;
  const resourceText = () => {
    const value = resource() ?? null;
    if (value?.kind === 'session') {
      agents.version();
      const name = facts.sessions.get(value.session_id)?.name;
      if (name) return name;
    }
    return toolResourceText(value, props.directory);
  };
  const phase = () => body()?.phase;
  const running = () => phase() === 'preparing' || phase() === 'running';
  const failed = () => phase() === 'failed';
  const activate = async (event: MouseEvent) => {
    if (event.button || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    const value = resource();
    if (!value || running() || failed()) return;
    event.preventDefault();
    if (value.kind === 'session') navigate(sessionPath(value.session_id));
    else if (value.kind === 'url') inspect(workspace(), { kind: 'url', url: value.url });
    else if (value.kind === 'file' && props.directory)
      inspect(workspace(), {
        kind: 'file',
        directory: props.directory,
        path: value.path,
        line: value.line ?? undefined,
      });
    else if (value.kind === 'edit' && props.directory) {
      const target = workspace();
      if (!target) return;
      const lease = subscriptions.retainDetail(props.observed, props.sessionId, props.item.id);
      const signal = target.beginInspection();
      try {
        setInspectionError('');
        const detail = await lease.load();
        if (signal.aborted || !alive) return;
        const input = detail?.body;
        if (input?.kind !== 'tool') throw new Error('工具详情不可用');
        const valueInput = input?.kind === 'tool' ? input.input : null;
        const edits = editsOf(
          valueInput && typeof valueInput === 'object' && !Array.isArray(valueInput)
            ? valueInput.edits
            : undefined,
        );
        inspect(target, { kind: 'edit', directory: props.directory, path: value.path, edits });
      } catch (failure) {
        if (alive && !signal.aborted)
          setInspectionError(failure instanceof Error ? failure.message : String(failure));
      } finally {
        lease.release();
      }
    }
  };
  const href = () => {
    const value = resource();
    if (value?.kind === 'session') return sessionPath(value.session_id);
    if (value?.kind === 'url') return value.url;
    if (value?.kind === 'file' && props.directory)
      return `/api/workspace/file?${new URLSearchParams({ directory: props.directory, path: value.path })}`;
    return undefined;
  };
  return (
    <Collapsible
      ref={card}
      class="tool-card"
      classList={{ failed: failed() }}
      data-tool={body()?.name}
      open={open()}
      onOpenChange={(value) => {
        prepareDisclosure(card, true);
        setOpen(value);
        if (value) {
          props.expanded.add(props.item.id);
          revealProcessExpansion(card);
        } else props.expanded.delete(props.item.id);
      }}
    >
      <div class="tool-card-header">
        <Collapsible.Trigger
          class="tool-name tool-block"
          classList={{ 'text-shimmer': running() }}
          aria-busy={running()}
        >
          {displayToolName(body()?.name ?? '')}
        </Collapsible.Trigger>
        <Show when={resourceText() || body()?.description}>
          <span class="tool-preview">
            <Show
              when={resourceText()}
              fallback={
                <span class="tool-hint tool-summary-text" title={body()?.description}>
                  {body()?.description}
                </span>
              }
            >
              <Show
                when={href()}
                fallback={
                  <Button
                    class="tool-file"
                    disabled={running() || failed() || resource()?.kind !== 'edit'}
                    onClick={activate}
                  >
                    {resourceText()}
                  </Button>
                }
              >
                {(url) => (
                  <a
                    class="tool-file"
                    href={running() || failed() ? undefined : url()}
                    aria-disabled={running() || failed() || undefined}
                    onClick={activate}
                    target={resource()?.kind === 'url' ? '_blank' : undefined}
                    rel="noopener noreferrer"
                  >
                    {resourceText()}
                  </a>
                )}
              </Show>
            </Show>
          </span>
        </Show>
      </div>
      <Show when={inspectionError() || read.error()}>
        <div class="read-error" role="alert">
          {inspectionError() || read.error()}{' '}
          <Button
            class="text-button"
            onClick={() => {
              setInspectionError('');
              read.retry();
            }}
          >
            重试
          </Button>
        </div>
      </Show>
      <DetailContent bodyClass="tool-card-body">
        <Show when={read.loading() && !detail()}>
          <Spinner />
        </Show>
        <Show when={detail()}>
          {(value) => (
            <>
              <Show when={value().input !== null || phase() !== 'preparing'}>
                <ToolSection kind="input" text={JSON.stringify(value().input, null, 2)} />
              </Show>
              <Show when={phase() === 'preparing'}>
                <span role="status">等待执行…</span>
              </Show>
              <Show when={result()}>
                {(output) => (
                  <ToolSection kind="output" text={output().text}>
                    <Show
                      when={body()?.name === 'webfetch' && !output().failed}
                      fallback={
                        <pre
                          class={`tool-text ${styles.text} ${styles.output}`}
                          classList={{ 'tool-error': output().failed, [styles.error]: output().failed }}
                          role={output().failed ? 'alert' : undefined}
                        >
                          {output().text}
                        </pre>
                      }
                    >
                      <Markdown text={output().text} directory={props.directory} variant="detail" />
                    </Show>
                    <For each={output().attachments}>
                      {(content) => (
                        <InputPart sessionId={props.sessionId} itemId={props.item.id} content={content} />
                      )}
                    </For>
                  </ToolSection>
                )}
              </Show>
            </>
          )}
        </Show>
      </DetailContent>
    </Collapsible>
  );
}

function ToolSection(props: { kind: 'input' | 'output'; text: string; children?: JSX.Element }) {
  const label = () => (props.kind === 'input' ? '输入' : '输出');
  return (
    <section class={`tool-section tool-${props.kind}`} aria-label={label()}>
      <div class="tool-section-heading">
        <span>{label()}</span>
        <IconButton
          variant="action"
          data-copy-output={props.kind === 'output' ? '' : undefined}
          aria-label={`复制${label()}`}
          tooltip={`复制${label()}`}
          onClick={() => actions.copyText(props.text)}
        >
          <Icon name="copy" />
        </IconButton>
      </div>
      <Show when={props.children} fallback={<pre class={`tool-text ${styles.text}`}>{props.text}</pre>}>
        {props.children}
      </Show>
    </section>
  );
}
