import { ScrollArea } from './scroll-area';
import { Collapsible } from '@kobalte/core/collapsible';
import {
  createVirtualizer,
  defaultRangeExtractor,
  elementScroll,
  observeElementOffset,
  observeElementRect,
} from '@tanstack/solid-virtual';
import { openProjectDialog } from '../overlays';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import {
  createMemo,
  createContext,
  useContext,
  createRenderEffect,
  For,
  Match,
  Show,
  Switch,
  onCleanup,
  onMount,
} from 'solid-js';
import type { JSX } from 'solid-js';
import {
  ui as currentUi,
  conversation,
  disclosures,
  conversationNodes,
  setRevealEntry,
  workspaceKey,
  workspaces,
  tailFollows,
  type Workspace,
} from '../store';
import { render } from 'solid-js/web';
const WorkspaceContext = createContext<() => Workspace>();
const workspace = () => useContext(WorkspaceContext)!;
const PageNode = createContext<HTMLElement>();
import { inputText, senderName } from '../state';
import type { ActiveTurn, Item, SessionInput, ToolCall, Turn } from '../types';
import { Icon, Spinner } from './icon';
import { Markdown } from './markdown';
import { ResourceText } from './resource-text';
import { inspect } from '../inspector';
import {
  changeCounts,
  collapseWhitespace,
  displayLabel,
  displayUrl,
  editsOf,
  groupEntries,
  lineCount,
  listedAgents,
  messageBody,
  numberArg,
  parseGlob,
  parseGrep,
  shortPath,
  stringArg,
  toolDetail,
  toolOf,
  uniqueDetails,
} from '../tool-preview';

let readingAnchor: { trigger: HTMLElement; top: number } | null = null;
function holdReading(trigger: Element | null) {
  actions.pauseTailFollow();
  const root = document.getElementById('conversation');
  if (!root || !(trigger instanceof HTMLElement) || !root.contains(trigger)) {
    readingAnchor = null;
    return;
  }
  readingAnchor = {
    trigger,
    top: trigger.getBoundingClientRect().top - root.getBoundingClientRect().top,
  };
}
function restoreReadingAnchor(adjust: (delta: number) => void) {
  const anchor = readingAnchor;
  if (!anchor) return;
  if (performance.now() >= currentUi.tailHoldUntil) {
    readingAnchor = null;
    return;
  }
  const root = document.getElementById('conversation');
  if (!root || !anchor.trigger.isConnected) return;
  const delta = anchor.trigger.getBoundingClientRect().top - root.getBoundingClientRect().top - anchor.top;
  if (Math.abs(delta) > 1) adjust(delta);
}
function Disclosure(props: {
  name: string;
  class: string;
  expanded?: boolean;
  summary: JSX.Element;
  summaryClass?: string;
  children: JSX.Element;
}) {
  const state = workspace();
  const open = () => {
    conversation.version();
    return state().disclosures.get(props.name) ?? props.expanded ?? false;
  };
  return (
    <Collapsible
      class={props.class}
      data-disclosure={props.name}
      open={open()}
      forceMount
      onOpenChange={(value) => {
        state().disclosures.set(props.name, value);
        conversation.publish();
      }}
    >
      <Collapsible.Trigger
        class={`disclosure-trigger ${props.summaryClass ?? ''}`}
        onClick={(event) => {
          if (event.currentTarget instanceof HTMLElement) holdReading(event.currentTarget);
        }}
      >
        {props.summary}
      </Collapsible.Trigger>
      <Collapsible.Content class="disclosure-content" hidden={!open()}>
        {props.children}
      </Collapsible.Content>
    </Collapsible>
  );
}
function MessageActions(props: { text: string; turnId?: string; user?: boolean }) {
  const label = () => (props.user ? '复制消息' : '复制回复');
  return (
    <div class="message-actions">
      <Button
        class="copy-button message-copy"
        type="button"
        onClick={() => actions.copyText(props.text)}
        data-copy-turn={props.turnId}
        aria-label={label()}
        title={label()}
      >
        <Icon name="copy" />
      </Button>
    </div>
  );
}
function InputMessage(props: { message: SessionInput }) {
  const user = () => props.message.source === 'user';
  return (
    <article
      class={`message ${user() ? 'user-message' : 'agent-message'}`}
      aria-label={user() ? '用户消息' : senderName(props.message)}
    >
      <div class="message-body">
        <Show when={!user()}>
          <div class="message-label">
            {senderName(props.message)}
            <span class="message-tag">{props.message.source === 'system' ? '系统通知' : 'Agent 消息'}</span>
          </div>
        </Show>
        <div class="prose">{inputText(props.message)}</div>
      </div>
      <MessageActions text={inputText(props.message)} user={user()} />
    </article>
  );
}
function toolText(tool: ToolCall): string | null {
  if (tool.result && 'Err' in tool.result) return tool.result.Err;
  const output = tool.result && 'Ok' in tool.result ? tool.result.Ok : null;
  if (typeof output === 'string') return output;
  return output?.text ?? null;
}
function ToolTitle(props: { tool: ToolCall }) {
  const failed = () => !!props.tool.result && 'Err' in props.tool.result;
  return (
    <>
      <strong>{displayLabel(props.tool.name)}</strong>
      <Show when={failed()}>
        <span class="tool-status failed" title="失败" role="img" aria-label="工具执行失败">
          <Icon name="close" />
        </span>
      </Show>
      <span class="sr-only">{!props.tool.result ? '执行中' : failed() ? '失败' : '已完成'}</span>
    </>
  );
}
function ToolOutput(props: { tool: ToolCall; copy?: boolean }) {
  const page = workspace();
  const text = () => toolText(props.tool);
  const received = () => {
    const output = props.tool.result && 'Ok' in props.tool.result ? props.tool.result.Ok : null;
    return typeof output === 'object' && output ? (output.messages?.length ?? 0) : 0;
  };
  return (
    <Show when={text() != null} fallback={<p class="empty-copy">等待工具执行结果…</p>}>
      <div class="tool-output">
        <Show when={props.copy !== false}>
          <div class="tool-output-heading">
            <span>结果{received() ? ` · 接收 ${received()} 条消息` : ''}</span>
            <Button
              class="copy-button"
              type="button"
              onClick={() => actions.copyText(text() ?? '')}
              data-copy-output
              aria-label="复制工具结果"
              title="复制工具结果"
            >
              <Icon name="copy" />
            </Button>
          </div>
        </Show>
        <pre>
          <ResourceText text={text() ?? ''} directory={page().project?.directory} />
        </pre>
      </div>
    </Show>
  );
}
function openFile(directory: string | undefined, path: string, line?: number) {
  if (directory) inspect({ kind: 'file', directory, path, line });
}
function ReadTool(props: { tool: ToolCall }) {
  return <ReadGroup tools={[props.tool]} />;
}
function EditTool(props: { tool: ToolCall }) {
  const page = workspace();
  const path = () => stringArg(props.tool.arguments, 'path');
  const edits = () => editsOf(props.tool.arguments.edits);
  const counts = () => changeCounts(edits());
  return (
    <div class="tool-card tool-edit" data-tool="edit">
      <Button
        class="tool-card-header"
        type="button"
        disabled={!path() || !page().project}
        aria-label={`在 Git 中查看 ${path() ?? ''}`}
        onClick={() => {
          const directory = page().project?.directory;
          const file = path();
          if (directory && file) inspect({ kind: 'edit', directory, path: file, edits: edits() });
        }}
      >
        <ToolTitle tool={props.tool} />
        <Show when={path()}>
          <span class="tool-hint" title={path()}>
            {path()}
          </span>
        </Show>
        <Show when={counts().added || counts().removed}>
          <span class="tool-stat added">+{counts().added}</span>
          <span class="tool-stat removed">-{counts().removed}</span>
        </Show>
      </Button>
    </div>
  );
}
function WriteTool(props: { tool: ToolCall }) {
  const page = workspace();
  const path = () => stringArg(props.tool.arguments, 'path');
  const lines = () => lineCount(stringArg(props.tool.arguments, 'content') ?? '');
  return (
    <div class="tool-card tool-write" data-tool="write">
      <Button
        class="tool-card-header"
        type="button"
        disabled={!path() || !page().project}
        aria-label={`打开文件 ${path() ?? ''}`}
        onClick={() => {
          const file = path();
          if (file) openFile(page().project?.directory, file);
        }}
      >
        <ToolTitle tool={props.tool} />
        <Show when={path()}>
          <span class="tool-hint" title={path()}>
            {path()} ({lines()} lines)
          </span>
        </Show>
      </Button>
    </div>
  );
}
function WebTool(props: { tool: ToolCall }) {
  const url = () => stringArg(props.tool.arguments, 'url');
  const shown = () => displayUrl(url() ?? '');
  return (
    <div class="tool-card tool-web" data-tool="webfetch">
      <Button
        class="tool-card-header"
        type="button"
        disabled={!url()}
        aria-label={`打开网页 ${shown()}`}
        onClick={() => url() && inspect({ kind: 'url', url: url()! })}
      >
        <ToolTitle tool={props.tool} />
        <Show when={url()}>
          <span class="tool-hint" title={url()}>
            {shown()}
          </span>
        </Show>
      </Button>
    </div>
  );
}
function BashTool(props: { tool: ToolCall }) {
  const command = () => stringArg(props.tool.arguments, 'command') ?? '';
  const cwd = () => stringArg(props.tool.arguments, 'cwd');
  return (
    <Disclosure
      name={`tool:${props.tool.id}`}
      class="tool-card tool-bash"
      summaryClass="tool-card-header"
      summary={
        <>
          <ToolTitle tool={props.tool} />
          <Show when={command()}>
            <span class="tool-hint tool-command" title={command()}>
              {collapseWhitespace(command())}
            </span>
          </Show>
        </>
      }
    >
      <div class="tool-card-body">
        <Show when={cwd()}>
          <p class="tool-meta">{cwd()}</p>
        </Show>
        <ToolOutput tool={props.tool} />
      </div>
    </Disclosure>
  );
}
function SearchTool(props: { tool: ToolCall }) {
  const page = workspace();
  const text = () => toolText(props.tool) ?? '';
  const grep = () => (props.tool.name === 'grep' ? parseGrep(text()) : null);
  const glob = () => (props.tool.name === 'glob' ? parseGlob(text()) : null);
  const pattern = () => stringArg(props.tool.arguments, 'pattern') ?? '';
  const open = (path: string, line?: number) => openFile(page().project?.directory, path, line);
  return (
    <Disclosure
      name={`tool:${props.tool.id}`}
      class={`tool-card tool-${props.tool.name}`}
      summaryClass="tool-card-header"
      summary={
        <>
          <ToolTitle tool={props.tool} />
          <Show when={pattern()}>
            <span class="tool-hint" title={pattern()}>
              {pattern()}
            </span>
          </Show>
        </>
      }
    >
      <div class="tool-card-body">
        <Show
          when={grep()}
          fallback={
            <Show when={glob()} fallback={<ToolOutput tool={props.tool} copy={false} />}>
              <p class="tool-meta">{glob()!.summary}</p>
              <For each={glob()!.paths}>
                {(path) => (
                  <Button class="tool-match" type="button" onClick={() => open(path)}>
                    {path}
                  </Button>
                )}
              </For>
            </Show>
          }
        >
          <p class="tool-meta">{grep()!.summary}</p>
          <For each={grep()!.matches}>
            {(match) => (
              <Button class="tool-match" type="button" onClick={() => open(match.path, match.line)}>
                <span>
                  {shortPath(match.path)}:{match.line}
                </span>
                <span class="tool-match-text">{match.text}</span>
              </Button>
            )}
          </For>
        </Show>
      </div>
    </Disclosure>
  );
}
function CollabTool(props: { tool: ToolCall }) {
  const args = () => props.tool.arguments;
  const detail = () => {
    switch (props.tool.name) {
      case 'agent':
        return stringArg(args(), 'profile') || 'default';
      case 'agent_status':
        return stringArg(args(), 'agent') || 'all agents';
      case 'wait_agent':
        return listedAgents(args().agents);
      case 'skill':
        return stringArg(args(), 'name') ?? '';
      default:
        return stringArg(args(), 'agent') ?? '';
    }
  };
  const prompt = () => (props.tool.name === 'agent' ? stringArg(args(), 'prompt') : undefined);
  const message = () => (props.tool.name === 'message' ? messageBody(args().message) : '');
  return (
    <Disclosure
      name={`tool:${props.tool.id}`}
      class={`tool-card tool-${props.tool.name.replace('_', '-')}`}
      summaryClass="tool-card-header"
      summary={
        <>
          <ToolTitle tool={props.tool} />
          <Show when={detail()}>
            <span class="tool-hint" title={detail()}>
              {detail()}
            </span>
          </Show>
        </>
      }
    >
      <div class="tool-card-body">
        <Show when={prompt()}>
          <p class="tool-prose">{prompt()}</p>
        </Show>
        <Show when={message()}>
          <p class="tool-prose">{message()}</p>
        </Show>
        <ToolOutput tool={props.tool} copy={false} />
      </div>
    </Disclosure>
  );
}
function GenericTool(props: { tool: ToolCall }) {
  const failed = () => !!props.tool.result && 'Err' in props.tool.result;
  const hint = () => {
    const value =
      props.tool.arguments.command ??
      props.tool.arguments.path ??
      props.tool.arguments.pattern ??
      props.tool.arguments.agent;
    return typeof value === 'string' ? value : '';
  };
  return (
    <Disclosure
      name={`tool:${props.tool.id}`}
      class={`tool-card ${failed() ? 'failed' : ''}`}
      summaryClass="tool-card-header"
      summary={
        <>
          <ToolTitle tool={props.tool} />
          <Show when={hint()}>
            <span class="tool-hint" title={hint()}>
              {hint()}
            </span>
          </Show>
        </>
      }
    >
      <div class="tool-card-body">
        <ToolOutput tool={props.tool} />
        <details class="tool-arguments">
          <summary>参数</summary>
          <pre>{JSON.stringify(props.tool.arguments, null, 2)}</pre>
        </details>
      </div>
    </Disclosure>
  );
}
function ToolCard(props: { tool: ToolCall }) {
  const failed = () => !!props.tool.result && 'Err' in props.tool.result;
  const kind = () => (failed() && props.tool.name !== 'bash' ? 'generic' : props.tool.name);
  return (
    <Switch fallback={<GenericTool tool={props.tool} />}>
      <Match when={kind() === 'read'}>
        <ReadTool tool={props.tool} />
      </Match>
      <Match when={kind() === 'edit'}>
        <EditTool tool={props.tool} />
      </Match>
      <Match when={kind() === 'write'}>
        <WriteTool tool={props.tool} />
      </Match>
      <Match when={kind() === 'webfetch'}>
        <WebTool tool={props.tool} />
      </Match>
      <Match when={kind() === 'bash'}>
        <BashTool tool={props.tool} />
      </Match>
      <Match when={kind() === 'grep' || kind() === 'glob'}>
        <SearchTool tool={props.tool} />
      </Match>
      <Match when={['skill', 'agent', 'agent_status', 'message', 'wait_agent', 'remove'].includes(kind())}>
        <CollabTool tool={props.tool} />
      </Match>
    </Switch>
  );
}
function ReadGroup(props: { tools: ToolCall[] }) {
  const page = workspace();
  const files = () => {
    const seen = new Set<string>();
    return props.tools.flatMap((tool) => {
      const path = stringArg(tool.arguments, 'path') ?? '';
      const line = numberArg(tool.arguments, 'offset');
      const label = `${shortPath(path)}${line ? `:${line}` : ''}`;
      if (!path || seen.has(label)) return [];
      seen.add(label);
      return [{ id: tool.id, path, line, label }];
    });
  };
  const running = () => props.tools.some((tool) => !tool.result);
  return (
    <div class="tool-card tool-read tool-group" data-tool="read">
      <div class="tool-card-header">
        <strong>Read</strong>
        <span class="tool-files">
          <For each={files().map((file) => file.id)}>
            {(id, index) => {
              const file = () => files().find((item) => item.id === id)!;
              return (
                <>
                  {index() > 0 ? <span class="tool-sep">, </span> : null}
                  <Button
                    class="tool-file"
                    type="button"
                    disabled={!page().project}
                    aria-label={`打开文件 ${file().label}`}
                    title={file().path}
                    onClick={() => {
                      const current = file();
                      openFile(page().project?.directory, current.path, current.line);
                    }}
                  >
                    {file().label}
                  </Button>
                </>
              );
            }}
          </For>
        </span>
        <span class="sr-only">{running() ? '执行中' : '已完成'}</span>
      </div>
    </div>
  );
}
function ToolGroup(props: { name: string; entries: { item: Item }[] }) {
  const tools = () => props.entries.map((entry) => toolOf(entry.item)!);
  const detail = () => uniqueDetails(tools().map((tool) => toolDetail(tool.name, tool.arguments)));
  return (
    <Show
      when={props.name === 'read'}
      fallback={
        <Disclosure
          name={`group:${tools()[0]?.id ?? props.name}`}
          class={`tool-card tool-group tool-${props.name.replace('_', '-')}`}
          summaryClass="tool-card-header"
          summary={
            <>
              <strong>{displayLabel(props.name)}</strong>
              <Show when={detail()}>
                <span class="tool-hint" title={detail()}>
                  {detail()}
                </span>
              </Show>
              <span class="sr-only">{tools().some((tool) => !tool.result) ? '执行中' : '已完成'}</span>
            </>
          }
        >
          <div class="tool-card-body">
            <For each={tools().map((tool) => tool.id)}>
              {(id) => <ToolCard tool={tools().find((tool) => tool.id === id)!} />}
            </For>
          </div>
        </Disclosure>
      }
    >
      <ReadGroup tools={tools()} />
    </Show>
  );
}
const TAIL_SLACK = 8;

/** Live reasoning tails the latest six lines. Folding stays on the disclosure. */
function ThoughtStream(props: { text: string; streaming?: boolean; directory?: string }) {
  let viewport: HTMLDivElement | undefined;
  let following = true;
  let scrollTop = 0;
  let sticking = false;
  let streaming = false;
  const stick = () => {
    const selection = document.getSelection();
    if (
      !viewport ||
      !props.streaming ||
      !following ||
      (selection && !selection.isCollapsed && viewport.contains(selection.anchorNode))
    )
      return;
    sticking = true;
    viewport.scrollTop = viewport.scrollHeight;
    scrollTop = viewport.scrollTop;
    sticking = false;
  };
  createRenderEffect(() => {
    if (props.streaming && !streaming) following = true;
    streaming = !!props.streaming;
    props.text;
    queueMicrotask(stick);
  });
  onMount(() => {
    const content = viewport?.firstElementChild;
    if (!content) return;
    const observer = new ResizeObserver(stick);
    observer.observe(content);
    onCleanup(() => observer.disconnect());
  });
  return (
    <div
      class="thought-stream"
      data-streaming={props.streaming ? '' : undefined}
      ref={viewport}
      onScroll={() => {
        if (!viewport || sticking) return;
        const top = viewport.scrollTop;
        const atBottom = viewport.scrollHeight - viewport.clientHeight - top < TAIL_SLACK;
        // Growth can emit scroll without moving. Only an upward move pauses the tail.
        following = atBottom || (following && top >= scrollTop);
        scrollTop = top;
      }}
    >
      <Markdown text={props.text} streaming={props.streaming} directory={props.directory} />
    </div>
  );
}
function StepItem(props: { item: Item; name: string; live?: boolean; thinking?: boolean }) {
  const page = workspace();
  return (
    <>
      <Show when={'Text' in props.item ? props.item.Text : undefined}>
        {(text) => <Markdown text={text()} streaming={props.live} directory={page().project?.directory} />}
      </Show>
      <Show when={'Thought' in props.item ? props.item.Thought : undefined}>
        {(thought) => (
          <Disclosure
            name={props.name}
            class="thought-block"
            expanded={props.thinking}
            summary={
              <Show
                when={props.thinking}
                fallback={<>思考过程{thought().elapsed_seconds ? ` · ${thought().elapsed_seconds} s` : ''}</>}
              >
                <Spinner />
                正在思考…
              </Show>
            }
          >
            <ThoughtStream
              text={thought().text}
              streaming={props.thinking}
              directory={page().project?.directory}
            />
          </Disclosure>
        )}
      </Show>
      <Show when={'ToolCall' in props.item ? props.item.ToolCall : undefined}>
        {(tool) => <ToolCard tool={tool()} />}
      </Show>
    </>
  );
}
function TurnView(props: { id: string; register: (node: HTMLElement) => void }) {
  const state = workspace();
  // Settled turns keep a stable object, so streaming tokens do not rebuild their markdown.
  const turn = createMemo((): Turn | ActiveTurn => {
    const page = state();
    const active = page.transcript.active;
    if (active?.id === props.id)
      return {
        id: active.id,
        input: active.input,
        steps: active.steps,
        text: active.text,
        thought: active.thought,
        tools: active.tools,
        preview: active.preview,
      };
    return page.transcript.turns.find((item) => item.id === props.id)!;
  });
  const active = createMemo(() =>
    state().transcript.active?.id === props.id ? (turn() as ActiveTurn) : null,
  );
  const output = createMemo(() => {
    const current = turn();
    const live = active();
    const saved = current.steps.flatMap((step, index) =>
      step.items.map((item, itemIndex) => ({ key: `${index}:${itemIndex}`, item, live: false })),
    );
    if (!live) return saved;
    const preview: Item[] = [
      ...(live.thought ? [{ Thought: { text: live.thought, elapsed_seconds: 0 } }] : []),
      ...(live.text ? [{ Text: live.text }] : []),
      ...live.tools.map((tool) => ({ ToolCall: tool })),
    ];
    return [
      ...saved,
      ...preview.map((item, index) => ({ key: `${current.steps.length}:${index}`, item, live: true })),
    ];
  });
  const segments = createMemo(() => groupEntries(output()));
  const thinking = () => active()?.preview === 'thought';
  const disclosureName = (entry: { key: string; item: Item; live: boolean }) =>
    entry.live && thinking() && 'Thought' in entry.item
      ? `thinking:${props.id}:${turn().steps.length}`
      : `thought:${props.id}:${entry.key}`;
  const error = () => {
    const result = turn().result;
    return result && typeof result === 'object' && 'Failed' in result ? result.Failed : '';
  };
  return (
    <section class="turn" data-turn={props.id} data-entry={props.id} ref={props.register}>
      <InputMessage message={turn().input} />
      <article class="message assistant-message" aria-label="Ash 回复" aria-busy={!!active()}>
        <div class="message-body">
          <For each={segments().map((segment) => segment.id)}>
            {(id) => {
              // For keeps a stable id mounted. Read the latest segment in JSX so each event appends.
              const segment = () => segments().find((item) => item.id === id)!;
              const grouped = () => {
                const current = segment();
                return current.kind === 'group' ? current : undefined;
              };
              const entry = () => {
                const current = segment();
                return current.kind === 'entry' ? current : undefined;
              };
              return (
                <Show
                  when={grouped()}
                  fallback={
                    <StepItem
                      item={entry()!.entry.item}
                      name={disclosureName(entry()!.entry)}
                      live={entry()!.entry.live}
                      thinking={entry()!.entry.live && thinking() && 'Thought' in entry()!.entry.item}
                    />
                  }
                >
                  {(current) => <ToolGroup name={current().name} entries={current().entries} />}
                </Show>
              );
            }}
          </For>
          <Show when={error()}>
            <p class="form-error">{error()}</p>
          </Show>
          <Show
            when={
              active() &&
              !active()!.text &&
              !active()!.thought &&
              !turn().steps.length &&
              !active()!.tools.length
            }
          >
            <p class="empty-copy working">
              <span class="working-dot" />
              正在处理消息…
            </p>
          </Show>
        </div>
        <Show when={!active()}>
          <MessageActions
            text={turn()
              .steps.flatMap((step) => step.items.filter((item) => 'Text' in item).map((item) => item.Text))
              .join('\n\n')}
            turnId={props.id}
          />
        </Show>
      </article>
    </section>
  );
}
function Suggestions() {
  const choices = [
    { label: '了解项目', prompt: '帮我梳理这个项目的结构、入口和主要模块。', icon: 'panel' },
    { label: '检查问题', prompt: '检查这个项目里值得优先修复的问题，并说明原因。', icon: 'search' },
    { label: '开始修改', prompt: '我想修改一个功能，先帮我定位相关代码。', icon: 'pencil' },
  ] as const;
  return (
    <div class="suggestion-grid">
      <For each={choices}>
        {(choice) => (
          <Button
            class="suggestion"
            type="button"
            data-suggestion={choice.prompt}
            onClick={() => {
              const input = document.getElementById('message-input') as HTMLTextAreaElement;
              input.value = choice.prompt;
              actions.inputChanged();
              input.focus({ preventScroll: true });
            }}
          >
            <Icon name={choice.icon} />
            <span>{choice.label}</span>
            <Icon name="right" />
          </Button>
        )}
      </For>
    </div>
  );
}
function Welcome(props: { register: (node: HTMLElement) => void }) {
  const page = workspace();
  const state = () => {
    conversation.version();
    return {
      active: !!(page().session || page().draft),
      ready: page().draft || page().ready,
      projects: page().projects.length,
    };
  };
  return (
    <div class="empty-state" data-entry="empty" ref={props.register}>
      <div class="hero-brand">ash.</div>
      <h1>
        {state().active
          ? state().ready
            ? '有什么需要帮忙的？'
            : '正在加载会话'
          : state().projects
            ? '开始一个新会话'
            : '你的项目，从这里开始'}
      </h1>
      <p>
        {state().active
          ? state().ready
            ? '描述你的任务，或提出一个关于项目的问题。'
            : '正在同步历史与执行状态…'
          : state().projects
            ? '在左侧新建会话，或打开历史对话。'
            : '打开项目目录，让 Ash 帮你阅读代码、修改文件和完成任务。'}
      </p>
      <Show
        when={state().active}
        fallback={
          <>
            <Button class="primary-button" type="button" data-open-project onClick={openProjectDialog}>
              <Icon name="folder" />
              打开项目
            </Button>
            <div class="welcome-notes">
              <span>流式对话</span>
              <span>工具执行</span>
              <span>多 Agent 协作</span>
            </div>
          </>
        }
      >
        <Show when={state().ready} fallback={<div class="loading-line" />}>
          <Suggestions />
        </Show>
      </Show>
    </div>
  );
}
// Keep component owners and their DOM alive while a page is detached. Markdown,
// tool disclosures and measured layout survive ordinary navigation.
export function Conversation() {
  let container!: HTMLDivElement;
  const pages = new Map<string, { node: HTMLDivElement; dispose: () => void }>();
  onMount(() => {
    const onToggle = (event: Event) => {
      const details = event.target;
      if (details instanceof HTMLDetailsElement) holdReading(details.querySelector('summary'));
    };
    container.addEventListener('toggle', onToggle);
    onCleanup(() => container.removeEventListener('toggle', onToggle));
  });
  onMount(() =>
    createRenderEffect(() => {
      conversation.version();
      const key = workspaceKey();
      let page = pages.get(key);
      if (!page) {
        const node = document.createElement('div');
        node.className = 'conversation-page';
        const initial = { ...currentUi, disclosures };
        const state = () => {
          conversation.version();
          return workspaceKey() === key ? { ...currentUi, disclosures } : (workspaces.get(key) ?? initial);
        };
        const dispose = render(
          () => (
            <PageNode.Provider value={node}>
              <WorkspaceContext.Provider value={state}>
                <ConversationEntries />
              </WorkspaceContext.Provider>
            </PageNode.Provider>
          ),
          node,
        );
        page = { node, dispose };
        pages.set(key, page);
      }
      if (container.firstChild !== page.node) {
        for (const node of container.querySelectorAll('.turn-highlight'))
          node.classList.remove('turn-highlight');
        container.replaceChildren(page.node);
      }
      for (const [id, saved] of pages) {
        if (id !== key && !workspaces.has(id)) {
          saved.dispose();
          pages.delete(id);
        }
      }
    }),
  );
  onCleanup(() => {
    for (const page of pages.values()) page.dispose();
  });
  return (
    <ScrollArea
      class="conversation-scroll"
      id="conversation"
      ref={container}
      tabindex="0"
      aria-label="对话历史"
      onAnimationEnd={(event) => {
        if (event.animationName === 'turn-highlight' && event.target instanceof HTMLElement)
          event.target.classList.remove('turn-highlight');
      }}
    />
  );
}
function transcriptKeys(ui: Workspace): string[] {
  if (!ui.session && !ui.draft) return ['empty'];
  const keys = ui.transcript.summary ? ['summary'] : [];
  keys.push(...ui.transcript.turns.map((turn) => turn.id));
  if (ui.transcript.active && !keys.includes(ui.transcript.active.id)) keys.push(ui.transcript.active.id);
  keys.push(...ui.pending.map((pending) => `pending:${pending.id}`));
  return keys.length ? keys : ['empty'];
}
function ConversationEntries() {
  const state = workspace();
  const page = useContext(PageNode)!;
  const rows = createMemo<string[]>((previous = []) => {
    const next = transcriptKeys(state());
    return previous.length === next.length && previous.every((key, index) => key === next[index])
      ? previous
      : next;
  });
  const empty = () => rows().length === 1 && rows()[0] === 'empty';
  createRenderEffect(() => {
    page.style.height = empty() ? '100%' : '';
  });
  return (
    <Show when={!empty()} fallback={<Entry name="empty" />}>
      <VirtualTranscript rows={rows()} page={page} />
    </Show>
  );
}
function VirtualTranscript(props: { rows: string[]; page: HTMLElement }) {
  let list: HTMLDivElement | undefined;
  let pinned: number[] = [];
  let pinFrame = 0;
  const state = workspace();
  const virtualizer = createVirtualizer<HTMLDivElement, HTMLDivElement>({
    get count() {
      return props.rows.length;
    },
    getScrollElement: () => document.getElementById('conversation') as HTMLDivElement | null,
    estimateSize: () => 168,
    overscan: 2,
    anchorTo: 'end',
    followOnAppend: true,
    scrollEndThreshold: 24,
    paddingStart: 16,
    paddingEnd: 16,
    getItemKey: (index) => props.rows[index] ?? `missing:${index}`,
    initialOffset: () => (currentUi.following ? Number.MAX_SAFE_INTEGER : currentUi.scrollTop),
    rangeExtractor: (range) => {
      const indexes = defaultRangeExtractor(range);
      const id = state().transcript.active?.id;
      const active = id ? props.rows.indexOf(id) : -1;
      const extra = [...pinned, ...(active < 0 || indexes.includes(active) ? [] : [active])].filter(
        (index) => index >= 0 && index < range.count,
      );
      if (!extra.length) return indexes;
      return [...new Set([...indexes, ...extra])].sort((a, b) => a - b);
    },
    scrollToFn: (offset, options, instance) => {
      if (!props.page.isConnected) return;
      if (list) list.style.height = `${instance.getTotalSize()}px`;
      elementScroll(offset, options, instance);
    },
    observeElementRect: (instance, cb) =>
      observeElementRect(instance, (rect) => {
        if (!props.page.isConnected || rect.height <= 0) return;
        cb(rect);
      }),
    observeElementOffset: (instance, cb) =>
      observeElementOffset(instance, (offset, isScrolling) => {
        if (!props.page.isConnected) return;
        cb(offset, isScrolling);
      }),
    measureElement: (element, _entry, instance) => {
      const index = instance.indexFromElement(element);
      const key =
        index >= 0 && index < instance.options.count ? instance.options.getItemKey(index) : undefined;
      const cached = key === undefined ? undefined : instance.itemSizeCache.get(key);
      // A detached or not-yet-laid-out row must not publish 0 and collapse the slot.
      if (!element.isConnected || !props.page.isConnected) return cached ?? 168;
      const height = Math.ceil(element.offsetHeight);
      return height > 0 ? height : (cached ?? 168);
    },
  });
  const resizeItem = virtualizer.resizeItem.bind(virtualizer);
  // A disclosure or streamed reply can grow by more than the viewport. Keep the
  // rows the reader is looking at mounted so the range swap cannot stack them.
  virtualizer.resizeItem = (index, size) => {
    const item = virtualizer.measurementsCache[index];
    const previous = item ? (virtualizer.itemSizeCache.get(item.key) ?? item.size) : undefined;
    const root = document.getElementById('conversation');
    if (
      root &&
      props.page.isConnected &&
      previous !== undefined &&
      Math.abs(size - previous) > root.clientHeight
    ) {
      const view = root.getBoundingClientRect();
      pinned = [...root.querySelectorAll<HTMLElement>('.conversation-row')].flatMap((element) => {
        const rect = element.getBoundingClientRect();
        if (rect.bottom <= view.top || rect.top >= view.bottom) return [];
        const value = Number(element.querySelector('[data-index]')?.getAttribute('data-index'));
        return Number.isInteger(value) ? [value] : [];
      });
      cancelAnimationFrame(pinFrame);
      pinFrame = requestAnimationFrame(() => {
        pinFrame = requestAnimationFrame(() => {
          pinned = [];
        });
      });
    }
    // Tail anchoring would scroll by the whole growth. A disclosure the reader
    // just opened must expand downward from its header instead.
    const stick = tailFollows();
    const anchorTo = virtualizer.options.anchorTo;
    if (!stick) virtualizer.options.anchorTo = 'start';
    try {
      resizeItem(index, size);
    } finally {
      if (!stick) virtualizer.options.anchorTo = anchorTo;
    }
    if (!stick) restoreReadingAnchor((delta) => virtualizer.scrollBy(delta));
  };
  const placed = createMemo(
    () => new Map(virtualizer.getVirtualItems().map((item) => [String(item.key), item])),
  );
  createRenderEffect(() => {
    conversation.version();
    if (!props.page.isConnected) return;
    const keys = props.rows;
    setRevealEntry((id) => {
      const index = keys.findIndex((key) => key === id || key === `pending:${id}`);
      if (index >= 0) virtualizer.scrollToIndex(index, { align: 'start' });
    });
    queueMicrotask(() => {
      if (!props.page.isConnected) return;
      for (const node of props.page.querySelectorAll<HTMLDivElement>('.conversation-row-content'))
        virtualizer.measureElement(node);
    });
  });
  onCleanup(() => cancelAnimationFrame(pinFrame));
  return (
    <div class="conversation-virtual" ref={list} style={{ height: `${virtualizer.getTotalSize()}px` }}>
      <For each={virtualizer.getVirtualItems().map((item) => String(item.key))}>
        {(key) => <ConversationRow rowKey={key} placed={placed()} measure={virtualizer.measureElement} />}
      </For>
    </div>
  );
}
function ConversationRow(props: {
  rowKey: string;
  placed: Map<string, { index: number; start: number; size: number }>;
  measure: (element: HTMLDivElement | null) => void;
}) {
  const item = () => props.placed.get(props.rowKey);
  return (
    <Show when={item()}>
      {(current) => (
        <div
          class="conversation-row"
          style={{
            transform: `translateY(${current().start}px)`,
            height: `${current().size}px`,
          }}
        >
          <div class="conversation-row-content" data-index={current().index} ref={props.measure}>
            <Entry name={props.rowKey} />
          </div>
        </div>
      )}
    </Show>
  );
}
function Entry(props: { name: string }) {
  const state = workspace();
  const register = (node: HTMLElement) => conversationNodes.set(props.name, node);
  onCleanup(() => conversationNodes.delete(props.name));
  if (props.name === 'empty') return <Welcome register={register} />;
  if (props.name === 'summary')
    return (
      <div data-entry="summary" ref={register}>
        <Disclosure name="summary" class="summary-card" summary="已压缩的历史摘要">
          <Markdown
            text={(() => {
              conversation.version();
              return state().transcript.summary ?? '';
            })()}
          />
        </Disclosure>
      </div>
    );
  if (props.name.startsWith('pending:')) {
    const pending = () => {
      conversation.version();
      return state().pending.find((pending) => `pending:${pending.id}` === props.name)!;
    };
    return (
      <article class="message user-message" data-entry={props.name} ref={register}>
        <div class="message-body">
          <div class="message-label">
            <span class="message-tag">
              {pending().status === 'uncertain'
                ? '待确认，可重试'
                : pending().status === 'accepted'
                  ? '已接受，等待执行'
                  : '正在发送…'}
            </span>
          </div>
          <div class="prose">{inputText(pending().input)}</div>
        </div>
        <MessageActions text={inputText(pending().input)} user />
      </article>
    );
  }
  return <TurnView id={props.name} register={register} />;
}
