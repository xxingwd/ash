import { useWorkspace } from '../workspace-context';
import { createMemo, createSignal, For, Show, useContext, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { IconButton } from './icon-button';
import { actions } from '../actions';
import { editsOf, inspect, ResourceHost, type PreviewTarget } from '../inspector';
import { revealExpansion } from '../reading';
import {
  displayToolName,
  displayUrl,
  headerLabel,
  readLine,
  stringArg,
  toolOutputText,
  type Tool,
} from '../tool-display';
import type { ToolCall } from '../tool-display';
import { Icon } from './icon';
import { Markdown } from './markdown';

type ToolTarget = Exclude<PreviewTarget, { kind: 'git' }>;

function openTarget(tool: Tool, directory?: string): ToolTarget | undefined {
  if (!directory) return;
  const path = stringArg(tool, 'path');
  switch (tool.name) {
    case 'read':
    case 'write':
      return path
        ? { kind: 'file', directory, path, line: tool.name === 'read' ? readLine(tool) : undefined }
        : undefined;
    case 'edit': {
      const edits = editsOf(tool.arguments.edits);
      return path && edits.length ? { kind: 'edit', directory, path, edits } : undefined;
    }
    case 'webfetch': {
      const url = stringArg(tool, 'url');
      return url && /^https?:\/\//i.test(url) ? { kind: 'url', url } : undefined;
    }
    default:
      return;
  }
}

function resourceHref(target: ToolTarget) {
  if (target.kind === 'url') return target.url;
  if (target.kind !== 'file') return;
  return `/api/workspace/file?${new URLSearchParams({ directory: target.directory, path: target.path })}`;
}

function plainClick(event: MouseEvent) {
  return !event.button && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey;
}

function openTitle(target: ToolTarget) {
  switch (target.kind) {
    case 'edit':
      return `查看本次修改：${target.path}`;
    case 'url':
      return displayUrl(target.url);
    case 'file':
      return `在 Explorer 中打开 ${target.path}${target.line ? `:${target.line}` : ''}`;
  }
}

function detailTitle(expanded: boolean, failed: number) {
  return failed && !expanded
    ? `${failed} 次工具调用失败，展开查看详情`
    : expanded
      ? '收起工具详情'
      : '展开工具详情';
}

function ToolControl(props: {
  target?: ToolTarget;
  class: string;
  name: string;
  failureLabel?: string;
  expanded: boolean;
  failed: number;
  children: JSX.Element;
}) {
  const workspace = useWorkspace();
  const resourceHost = useContext(ResourceHost);
  const href = () => {
    const value = props.target;
    return value ? resourceHref(value) : undefined;
  };
  const activate = (event: MouseEvent) => {
    if (!plainClick(event)) return;
    event.preventDefault();
    const value = props.target;
    if (value) inspect(workspace(), value, resourceHost);
  };
  const title = () => {
    const value = props.target;
    return value ? openTitle(value) : detailTitle(props.expanded, props.failed);
  };
  return (
    <Show
      when={props.target}
      fallback={
        <Collapsible.Trigger
          class={props.class}
          aria-label={
            props.failed ? `${props.failureLabel ?? props.name}，${props.failed} 次工具调用失败` : undefined
          }
          title={detailTitle(props.expanded, props.failed)}
        >
          {props.children}
        </Collapsible.Trigger>
      }
    >
      <Show
        when={href()}
        fallback={
          <Button class={props.class} title={title()} onClick={activate}>
            {props.children}
          </Button>
        }
      >
        {(href) => (
          <a
            class={props.class}
            href={href()}
            target={props.target?.kind === 'url' ? '_blank' : undefined}
            rel={props.target?.kind === 'url' ? 'noopener noreferrer' : undefined}
            title={title()}
            onClick={activate}
          >
            {props.children}
          </a>
        )}
      </Show>
    </Show>
  );
}

function ToolArguments(props: { tool: Tool; directory?: string; summary?: boolean }) {
  const preview = createMemo(() => headerLabel(props.tool, props.directory));
  return (
    <span class="tool-parameters">
      <Show when={preview()}>
        {(value) => (
          <span classList={{ 'tool-summary-text': props.summary }} title={value().title}>
            <Show when={value().text}>
              <span class="tool-hint">{value().text}</span>
            </Show>
            <Show when={value().changes}>
              {(changes) => (
                <>
                  {value().text ? ' ' : ''}
                  <span
                    class="tool-changes"
                    aria-label={`删除 ${changes().deletions} 行，新增 ${changes().additions} 行`}
                  >
                    −{changes().deletions} +{changes().additions}
                  </span>
                </>
              )}
            </Show>
          </span>
        )}
      </Show>
    </span>
  );
}

function ReadFile(props: {
  call: ToolCall;
  directory?: string;
  name: string;
  expanded: boolean;
  failures: number;
  grouped: boolean;
  running?: boolean;
}) {
  const failed = () => props.call.result?.kind === 'error';
  const preview = createMemo(() => headerLabel(props.call, props.directory));
  const target = () => (props.running || failed() ? undefined : openTarget(props.call, props.directory));
  return (
    <ToolControl
      target={target()}
      class={`${props.grouped ? 'tool-file' : 'tool-block'}${failed() ? ' tool-error' : ''}`}
      name={props.name}
      failureLabel={`${props.name}，${preview()?.title || '无路径'}`}
      expanded={props.expanded}
      failed={failed() ? props.failures : 0}
    >
      <Show when={!props.grouped}>
        <strong
          class="tool-name"
          classList={{ 'text-shimmer': props.running }}
          title={props.name}
          role={props.running ? 'status' : undefined}
          aria-label={props.running ? `${props.name}，执行中` : undefined}
        >
          {props.name}
        </strong>
      </Show>
      <span class="tool-file-label tool-summary-text" title={preview()?.title}>
        {preview()?.text || (props.grouped ? '（无路径）' : '')}
      </span>
    </ToolControl>
  );
}

/** The same compact header is used while running and after completion. */
export function ToolDetail(props: {
  tool: ToolCall;
  calls?: readonly ToolCall[];
  directory?: string;
  running?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}) {
  const [expanded, setExpanded] = createSignal(props.open ?? false);
  const name = () => displayToolName(props.tool.name);
  const failed = createMemo(() => props.calls?.filter((call) => call.result?.kind === 'error').length ?? 0);
  const groupedReads = () => props.tool.name === 'read' && (props.calls?.length ?? 0) > 1;
  const target = () => (props.running || failed() ? undefined : openTarget(props.tool, props.directory));
  let card!: HTMLDivElement;
  const changeExpanded = (next: boolean) => {
    setExpanded(next);
    props.onOpenChange?.(next);
    if (next) revealExpansion(card);
  };
  return (
    <Collapsible
      ref={card}
      class="tool-card"
      classList={{ failed: failed() > 0 }}
      data-tool={props.tool.name}
      open={expanded()}
      onOpenChange={changeExpanded}
      forceMount
    >
      <div class="tool-card-header">
        <Show
          when={props.tool.name === 'read'}
          fallback={
            <ToolControl
              target={target()}
              class="tool-block"
              name={name()}
              expanded={expanded()}
              failed={failed()}
            >
              <strong
                class="tool-name"
                classList={{ 'text-shimmer': props.running }}
                title={name()}
                role={props.running ? 'status' : undefined}
                aria-label={props.running ? `${name()}，执行中` : undefined}
              >
                {name()}
              </strong>
              <span class="tool-preview">
                <ToolArguments tool={props.tool} directory={props.directory} summary />
              </span>
            </ToolControl>
          }
        >
          <Show when={groupedReads()}>
            <strong class="tool-name" title={name()}>
              {name()}
            </strong>
          </Show>
          <span class="tool-files">
            <ReadFile
              call={props.tool}
              directory={props.directory}
              name={name()}
              expanded={expanded()}
              failures={failed()}
              grouped={groupedReads()}
              running={props.running}
            />
            <For each={props.calls?.slice(1)}>
              {(call) => (
                <ReadFile
                  call={call}
                  directory={props.directory}
                  name={name()}
                  expanded={expanded()}
                  failures={failed()}
                  grouped
                />
              )}
            </For>
          </span>
        </Show>
      </div>
      <Show when={!target()}>
        <Collapsible.Content class="tool-card-body" hidden={!expanded()}>
          <ToolResult call={props.tool} directory={props.directory} grouped={groupedReads()} />
          <For each={props.calls?.slice(1)}>
            {(call) => <ToolResult call={call} directory={props.directory} grouped />}
          </For>
        </Collapsible.Content>
      </Show>
    </Collapsible>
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
          class="step-action"
          data-copy-output={props.kind === 'output' ? '' : undefined}
          aria-label={copyLabel()}
          tooltip={copyLabel()}
          onClick={() => actions.copyText(props.text)}
        >
          <Icon name="copy" />
        </IconButton>
      </div>
      {props.children ?? <pre>{props.text}</pre>}
    </section>
  );
}

function ToolResult(props: { call: ToolCall; directory?: string; grouped: boolean }) {
  return (
    <div class="tool-result" data-call={props.call.id}>
      <Show when={props.grouped}>
        <ToolArguments tool={props.call} directory={props.directory} />
      </Show>
      <ToolSection kind="input" text={props.call.inputText} />
      <Show when={props.call.result}>
        {(result) => {
          const text = () => toolOutputText(result());
          const output = () => {
            const value = result();
            return value.kind === 'ok' ? value : undefined;
          };
          return (
            <ToolSection kind="output" text={text()}>
              <Show
                when={output()}
                fallback={
                  <p class="tool-error" role="alert">
                    {text()}
                  </p>
                }
              >
                {(value) => (
                  <div class="tool-output-content">
                    <Show when={props.call.name === 'webfetch'} fallback={<pre>{text()}</pre>}>
                      <Markdown text={text()} />
                    </Show>
                    <For each={value().attachments}>
                      {(part) =>
                        part.kind === 'image' ? (
                          <img
                            loading="lazy"
                            alt="工具图片"
                            src={`data:${part.media_type};base64,${part.data}`}
                          />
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
