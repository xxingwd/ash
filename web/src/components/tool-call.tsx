import { useWorkspace } from '../workspace-context';
import {
  createEffect,
  createMemo,
  createSignal,
  createRoot,
  untrack,
  onCleanup,
  onMount,
  For,
  Show,
  type JSX,
} from 'solid-js';
import { toolDetails, type DetailState } from '../tool-details';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { IconButton } from './icon-button';
import { actions } from '../actions';
import { editsOf, inspect } from '../inspector';
import { revealExpansion } from '../reading';
import { displayToolName, headerLabel, toolOutputText, type Tool, type ToolCall } from '../tool-display';
import { Icon } from './icon';
import { Markdown } from './markdown';
import { ScrollArea } from './scroll-area';
import { useNavigate } from '@solidjs/router';
import { sessionPath } from '../navigation';
import { DetailContent } from './detail-content';
import styles from './tool-call.module.css';

function ToolArguments(props: {
  tool: Tool;
  directory?: string;
  summary?: boolean;
  failed?: boolean;
  running?: boolean;
}) {
  const preview = createMemo(() => headerLabel(props.tool, props.directory));
  return (
    <span class="tool-parameters">
      <Show when={preview().text}>
        <span
          class="tool-file-label"
          classList={{
            [styles.file]: props.failed || props.running,
            [styles.failed]: props.failed,
            'text-shimmer': props.running,
            'tool-summary-text': props.summary,
          }}
          title={preview().title}
        >
          <span class="tool-hint">{preview().text}</span>
        </span>
      </Show>
      <Show when={preview().changes}>
        {(changes) => (
          <span
            class="tool-changes"
            aria-label={`删除 ${changes().deletions} 行，新增 ${changes().additions} 行`}
          >
            {' '}
            −{changes().deletions} +{changes().additions}
          </span>
        )}
      </Show>
    </span>
  );
}
function inputFor(id: { session_id: string; message_id: string; part_id: string }, signal: AbortSignal) {
  return new Promise<import('../protocol').Json>((resolve, reject) =>
    createRoot((dispose) => {
      const cancel = () => {
        reject(new Error('读取已取消'));
        dispose();
      };
      signal.addEventListener('abort', cancel, { once: true });
      onCleanup(() => signal.removeEventListener('abort', cancel));
      const lease = toolDetails.retainInput(id);
      onCleanup(lease.release);
      createEffect(() => {
        const state = lease.state();
        if (state.kind === 'loaded') {
          resolve(state.content);
          dispose();
        } else if (state.kind === 'failed') {
          reject(new Error(state.error));
          dispose();
        }
      });
    }),
  );
}
export function ToolDetail(props: {
  sessionId: string;
  messageId: string;
  tool: ToolCall;
  calls?: readonly ToolCall[];
  directory?: string;
  running?: boolean;
  live?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}) {
  const workspace = useWorkspace(),
    navigate = useNavigate();
  const pending = new AbortController();
  onCleanup(() => pending.abort());
  const [expanded, setExpanded] = createSignal(props.open ?? false),
    [error, setError] = createSignal(''),
    [reading, setReading] = createSignal<AbortSignal>();
  let card!: HTMLDivElement,
    alive = true;
  onCleanup(() => {
    alive = false;
  });
  const calls = () => props.calls ?? [props.tool];
  const callMap = createMemo(() => new Map(calls().map((call) => [call.partId, call])));
  const callIds = createMemo(() => [...callMap().keys()]);
  const failed = () => calls().filter((call) => call.summary?.success === false).length;
  const reads = () =>
    calls().length > 0 &&
    calls().every((call) => call.preview.resource?.kind === 'file' && call.preview.resource.read);
  const running = createMemo(() => props.running || (props.live && calls().some((call) => !call.summary)));
  const [chosen, setChosen] = createSignal<string>();
  const selectedId = createMemo(() => {
    const pick = chosen();
    return pick && callMap().has(pick) ? pick : props.tool.partId;
  });
  const selected = createMemo(() => callMap().get(selectedId()) ?? props.tool);
  const showCall = (call: ToolCall) => {
    setChosen(call.partId);
    if (!expanded()) {
      setExpanded(true);
      props.onOpenChange?.(true);
    }
    revealExpansion(card);
  };
  const callDisabled = (call: ToolCall) => running() || call.summary?.success === false;
  const actionable = (call: ToolCall) => {
    const resource = call.preview.resource;
    return !!resource && (resource.kind !== 'file' || !!props.directory);
  };
  const openTool = (call: ToolCall, event: MouseEvent) => {
    if (callDisabled(call)) {
      event.preventDefault();
      return;
    }
    void activate(call, event);
  };
  const blockUnavailable = (call: ToolCall, event: MouseEvent) => {
    if (callDisabled(call)) event.preventDefault();
  };
  const activate = async (call: ToolCall, event: MouseEvent) => {
    if (event.button || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const resource = call.preview.resource;
    if (!resource) return;
    event.preventDefault();
    setError('');
    const session = props.sessionId,
      message = props.messageId,
      part = call.partId;
    let signal = pending.signal;
    try {
      if (resource.kind === 'session') navigate(sessionPath(resource.session_id));
      else if (resource.kind === 'file' && props.directory)
        inspect(workspace(), {
          kind: 'file',
          directory: props.directory,
          path: resource.path,
          line: resource.line ?? undefined,
        });
      else if (resource.kind === 'url') inspect(workspace(), { kind: 'url', url: resource.url });
      else if (resource.kind === 'edit' && props.directory && workspace()) {
        const targetWorkspace = workspace()!;
        signal = AbortSignal.any([pending.signal, targetWorkspace.beginInspection()]);
        setReading(signal);
        const input = await inputFor({ session_id: session, message_id: message, part_id: part }, signal);
        if (
          signal.aborted ||
          props.sessionId !== session ||
          props.messageId !== message ||
          !callMap().has(part)
        )
          return;
        const edits = editsOf(
          input && typeof input === 'object' && !Array.isArray(input) ? input.edits : undefined,
        );
        inspect(targetWorkspace, { kind: 'edit', directory: props.directory, path: resource.path, edits });
      }
    } catch (error) {
      if (alive && !signal.aborted) setError(error instanceof Error ? error.message : String(error));
    } finally {
      if (alive && reading() === signal) setReading(undefined);
    }
  };
  const href = (call: ToolCall) => {
    const resource = call.preview.resource;
    if (resource?.kind === 'session') return sessionPath(resource.session_id);
    if (resource?.kind === 'url') return resource.url;
    if (resource?.kind === 'file' && props.directory)
      return `/api/workspace/file?${new URLSearchParams({ directory: props.directory, path: resource.path })}`;
  };
  return (
    <Collapsible
      ref={card}
      class="tool-card"
      classList={{ failed: failed() > 0 && !reads() }}
      data-tool={props.tool.name}
      open={expanded()}
      onOpenChange={(open) => {
        setExpanded(open);
        props.onOpenChange?.(open);
        if (open) revealExpansion(card);
      }}
    >
      <div class="tool-card-header">
        <Collapsible.Trigger
          class="tool-name tool-block"
          classList={{ 'text-shimmer': running() }}
          aria-busy={running()}
          title={expanded() ? '收起工具详情' : '展开工具详情'}
          aria-label={
            failed()
              ? `${displayToolName(props.tool.name)}，${failed()} 次工具调用失败`
              : running()
                ? `${displayToolName(props.tool.name)}，执行中`
                : undefined
          }
        >
          {displayToolName(props.tool.name)}
        </Collapsible.Trigger>
        <span classList={{ 'tool-files': reads(), 'tool-preview': !reads() }}>
          <For each={callIds()}>
            {(id) => {
              const call = () => callMap().get(id) ?? props.tool;
              const callFailed = () => call().summary?.success === false;
              const callRunning = () => !call().summary && !!props.live;
              return (
                <Show
                  when={reads()}
                  fallback={
                    <Show
                      when={actionable(call())}
                      fallback={<ToolArguments tool={call()} directory={props.directory} summary />}
                    >
                      <Show
                        when={href(call())}
                        fallback={
                          <Button
                            class="tool-file"
                            classList={{ 'text-shimmer': !!reading() }}
                            title="查看本次修改"
                            aria-busy={!!reading()}
                            aria-disabled={callDisabled(call()) ? true : undefined}
                            onClick={(event) => openTool(call(), event)}
                          >
                            <ToolArguments tool={call()} directory={props.directory} summary />
                          </Button>
                        }
                      >
                        {(url) => (
                          <a
                            class="tool-file"
                            title={
                              call().preview.resource?.kind === 'file'
                                ? '打开当前工作区文件'
                                : call().preview.resource?.kind === 'session'
                                  ? '打开会话'
                                  : '打开网页'
                            }
                            href={callDisabled(call()) ? undefined : url()}
                            aria-disabled={callDisabled(call()) ? true : undefined}
                            role={callDisabled(call()) ? 'link' : undefined}
                            tabIndex={callDisabled(call()) ? 0 : undefined}
                            onClick={(event) => openTool(call(), event)}
                            onAuxClick={(event) => blockUnavailable(call(), event)}
                            onContextMenu={(event) => blockUnavailable(call(), event)}
                            target={call().preview.resource?.kind === 'url' ? '_blank' : undefined}
                            rel="noopener noreferrer"
                          >
                            <ToolArguments tool={call()} directory={props.directory} summary />
                          </a>
                        )}
                      </Show>
                    </Show>
                  }
                >
                  <Button
                    class="tool-file"
                    classList={{ [styles.file]: true, [styles.failed]: callFailed() }}
                    title={`查看 ${headerLabel(call(), props.directory).text} 的调用详情`}
                    aria-busy={callRunning()}
                    aria-pressed={selectedId() === id}
                    onClick={() => showCall(call())}
                  >
                    <ToolArguments
                      tool={call()}
                      directory={props.directory}
                      summary
                      failed={callFailed()}
                      running={callRunning()}
                    />
                  </Button>
                </Show>
              );
            }}
          </For>
        </span>
      </div>
      <Show when={error()}>
        <div class="read-error" role="alert">
          {error()}
        </div>
      </Show>
      <DetailContent bodyClass="tool-card-body">
        <ToolResult
          call={selected()}
          sessionId={props.sessionId}
          messageId={props.messageId}
          directory={props.directory}
          grouped={calls().length > 1}
        />
      </DetailContent>
    </Collapsible>
  );
}

function ToolText(props: { text: string }) {
  return (
    <ScrollArea class="tool-scroll">
      <pre class="tool-text">{props.text}</pre>
    </ScrollArea>
  );
}

function ToolSection(props: { kind: 'input' | 'output'; text: string; children?: JSX.Element }) {
  const label = () => (props.kind === 'input' ? '输入' : '输出');
  const copyLabel = () => (props.kind === 'input' ? '复制参数' : '复制结果');
  return (
    <section class={`tool-section tool-${props.kind}`} aria-label={label()}>
      <div class="tool-section-heading">
        <span>{label()}</span>
        <IconButton
          variant="action"
          data-copy-output={props.kind === 'output' ? '' : undefined}
          aria-label={copyLabel()}
          tooltip={copyLabel()}
          onClick={() => actions.copyText(props.text)}
        >
          <Icon name="copy" />
        </IconButton>
      </div>
      {props.children ?? <ToolText text={props.text} />}
    </section>
  );
}

function ToolResult(props: {
  call: ToolCall;
  sessionId: string;
  messageId: string;
  directory?: string;
  grouped: boolean;
}) {
  const identity = createMemo(() => `${props.sessionId}/${props.messageId}/${props.call.partId}`);
  const inputReadable = createMemo(() => props.call.inputReadable);
  const finished = createMemo(() => !!props.call.summary);
  const [inputLease, setInputLease] = createSignal<ReturnType<typeof toolDetails.retainInput>>();
  const [near, setNear] = createSignal(false);
  let row!: HTMLDivElement;
  onMount(() => {
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) setNear(true);
      },
      {
        rootMargin: '600px',
      },
    );
    observer.observe(row);
    onCleanup(() => observer.disconnect());
  });
  createEffect(() => {
    toolDetails.version();
    if (!near() || !inputReadable()) return;
    identity();
    const retained = untrack(() =>
      toolDetails.retainInput({
        session_id: props.sessionId,
        message_id: props.messageId,
        part_id: props.call.partId,
      }),
    );
    setInputLease(retained);
    onCleanup(() => {
      retained.release();
      setInputLease(undefined);
    });
  });
  const inputState = () => inputLease()?.state();
  const inputText = createMemo(() => {
    const state = inputState();
    return state?.kind === 'loaded' ? JSON.stringify(state.content, null, 2) : '';
  });
  const [lease, setLease] = createSignal<ReturnType<typeof toolDetails.retainResult>>();
  createEffect(() => {
    toolDetails.version();
    if (!near() || !finished()) return;
    identity();
    const retained = untrack(() =>
      toolDetails.retainResult({
        session_id: props.sessionId,
        message_id: props.messageId,
        part_id: props.call.partId,
      }),
    );
    setLease(retained);
    onCleanup(() => {
      retained.release();
      setLease(undefined);
    });
  });
  const state = (): DetailState => lease()?.state() ?? { kind: 'idle' };
  const result = () => {
    const current = state();
    return current.kind === 'loaded' ? current.content : undefined;
  };
  return (
    <div
      class="tool-result"
      ref={row}
      data-call={props.call.id}
      role="group"
      aria-label={headerLabel(props.call, props.directory).text || displayToolName(props.call.name)}
    >
      <Show when={props.grouped}>
        <ToolArguments
          tool={props.call}
          directory={props.directory}
          failed={props.call.summary?.success === false}
        />
      </Show>
      <Show when={!inputReadable()}>
        <span role="status">等待执行…</span>
      </Show>
      <Show when={inputState()?.kind === 'loaded'}>
        <ToolSection kind="input" text={inputText()} />
      </Show>
      <Show when={inputState()?.kind === 'loading'}>
        <span role="status">正在读取参数…</span>
      </Show>
      <Show when={inputState()?.kind === 'failed'}>
        <div class="read-error" role="alert">
          {(inputState() as Extract<DetailState, { kind: 'failed' }>).error}{' '}
          <Button class="text-button" onClick={() => inputLease()?.retry()}>
            重试
          </Button>
        </div>
      </Show>
      <Show when={state().kind === 'loading'}>
        <span role="status">正在读取结果…</span>
      </Show>
      <Show when={state().kind === 'failed'}>
        <div class="read-error" role="alert">
          {(state() as Extract<DetailState, { kind: 'failed' }>).error}{' '}
          <Button class="text-button" onClick={() => lease()?.retry()}>
            重试
          </Button>
        </div>
      </Show>
      <Show when={result()}>
        {(result) => {
          const text = createMemo(() => toolOutputText(result()));
          const output = () => {
            const value = result();
            return value.kind === 'ok' ? value : undefined;
          };
          return (
            <ToolSection kind="output" text={text()}>
              <Show
                when={output()}
                fallback={
                  <ScrollArea class="tool-scroll">
                    <p class="tool-error" role="alert">
                      {text()}
                    </p>
                  </ScrollArea>
                }
              >
                {(value) => (
                  <div class="tool-output-content">
                    <Show
                      when={props.call.preview.resource?.kind === 'url'}
                      fallback={<ToolText text={text()} />}
                    >
                      <Markdown text={text()} />
                    </Show>
                    <For each={value().attachments}>
                      {(part) =>
                        part.kind === 'image' ? (
                          <img loading="lazy" alt="工具图片" src={part.url} />
                        ) : (
                          <Markdown text={part.text} />
                        )
                      }
                    </For>
                  </div>
                )}
              </Show>
            </ToolSection>
          );
        }}
      </Show>
    </div>
  );
}
