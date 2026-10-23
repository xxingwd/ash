import { useWorkspace } from '../workspace-context';
import { createMemo, createSignal, For, Show, useContext, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { editsOf, inspect, ResourceHost, type PreviewTarget } from '../inspector';
import { revealExpansion } from '../reading';
import { inputText } from '../state';
import {
  displayPath,
  displayUrl,
  editChanges,
  readLine,
  readRange,
  stringArg,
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
  expanded: boolean;
  failed: number;
  onToggle: (control: HTMLElement) => void;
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
    else props.onToggle(event.currentTarget as HTMLElement);
  };
  const title = () => {
    const value = props.target;
    return value ? openTitle(value) : detailTitle(props.expanded, props.failed);
  };
  return (
    <Show
      when={href()}
      fallback={
        <Button
          class={props.class}
          aria-expanded={props.target ? undefined : props.expanded}
          aria-label={props.failed ? `${props.name}，${props.failed} 次工具调用失败` : undefined}
          title={title()}
          onClick={activate}
        >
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
  );
}

function pathLabel(tool: Tool, directory?: string) {
  const path = stringArg(tool, 'path') ?? '';
  return tool.name === 'read' || tool.name === 'edit' ? displayPath(path, directory) : path;
}

function ToolArguments(props: { tool: Tool; directory?: string }) {
  const arg = (key: string) => stringArg(props.tool, key);
  const label = () => pathLabel(props.tool, props.directory);
  return (
    <span class="tool-parameters">
      {(() => {
        switch (props.tool.name) {
          case 'bash':
            return (
              <>
                <span class="tool-command tool-hint" title={arg('command')}>
                  {arg('command')}
                </span>
                <Show when={arg('cwd')}>
                  {(cwd) => (
                    <span class="tool-hint" title={cwd()}>
                      {cwd()}
                    </span>
                  )}
                </Show>
              </>
            );
          case 'grep':
          case 'glob':
            return (
              <>
                <span class="tool-command tool-hint" title={arg('pattern')}>
                  {arg('pattern')}
                </span>
                <Show when={arg('path')}>
                  <span class="tool-hint" title={arg('path')}>
                    {arg('path')}
                  </span>
                </Show>
                <Show when={arg('include')}>
                  <span class="tool-hint" title={arg('include')}>
                    {arg('include')}
                  </span>
                </Show>
              </>
            );
          case 'read':
          case 'write':
            return (
              <Show when={arg('path')}>
                <span class="tool-hint" title={arg('path')}>
                  {label()}
                  {props.tool.name === 'read' ? readRange(props.tool) : ''}
                </span>
              </Show>
            );
          case 'edit': {
            const edits = createMemo(() => editsOf(props.tool.arguments.edits));
            const changes = createMemo(() => editChanges(edits()));
            return (
              <>
                <Show when={arg('path')}>
                  <span class="tool-hint" title={arg('path')}>
                    {label()}
                  </span>
                </Show>
                <Show when={edits().length}>
                  <span
                    class="tool-changes"
                    aria-label={`删除 ${changes().deletions} 行，新增 ${changes().additions} 行`}
                  >
                    −{changes().deletions} +{changes().additions}
                  </span>
                </Show>
              </>
            );
          }
          case 'webfetch':
            return (
              <span class="tool-hint" title={arg('url')}>
                {arg('url') ? displayUrl(arg('url')!) : ''}
              </span>
            );
          default: {
            const preview = Object.entries(props.tool.arguments)
              .map(([key, value]) => `${key}: ${typeof value === 'string' ? value : JSON.stringify(value)}`)
              .join(' · ');
            return (
              <span class="tool-hint" title={preview}>
                {preview}
              </span>
            );
          }
        }
      })()}
    </span>
  );
}

function ReadFile(props: {
  call: ToolCall;
  directory?: string;
  name: string;
  expanded: boolean;
  failures: number;
  onToggle: (control: HTMLElement) => void;
}) {
  const failed = () => props.call.result.kind === 'error';
  const target = () => (failed() ? undefined : openTarget(props.call, props.directory));
  return (
    <ToolControl
      target={target()}
      class={failed() ? 'tool-file tool-read-file tool-error' : 'tool-file tool-read-file'}
      name={props.name}
      expanded={props.expanded}
      failed={failed() ? props.failures : 0}
      onToggle={props.onToggle}
    >
      <span class="tool-file-label">
        {pathLabel(props.call, props.directory)}
        {readRange(props.call)}
      </span>
    </ToolControl>
  );
}

/** The same compact header is used while running and after completion. */
export function ToolDetail(props: {
  tool: Tool;
  calls?: readonly ToolCall[];
  directory?: string;
  running?: boolean;
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
}) {
  const [expanded, setExpanded] = createSignal(props.open ?? false);
  const name = () => props.tool.name.charAt(0).toUpperCase() + props.tool.name.slice(1);
  const failed = createMemo(() => props.calls?.filter((call) => call.result.kind === 'error').length ?? 0);
  const groupedReads = () => props.tool.name === 'read' && (props.calls?.length ?? 0) > 1;
  const target = () => (props.running || failed() ? undefined : openTarget(props.tool, props.directory));
  const toggle = (control: HTMLElement) => {
    const next = !expanded();
    setExpanded(next);
    props.onOpenChange?.(next);
    if (next) revealExpansion(control.closest('.tool-card') ?? control);
  };
  return (
    <div class="tool-card" classList={{ failed: failed() > 0 }} data-tool={props.tool.name}>
      <div class="tool-card-header">
        <Show
          when={groupedReads()}
          fallback={
            <ToolControl
              target={target()}
              class={target() ? 'tool-block tool-open' : 'tool-block'}
              name={name()}
              expanded={expanded()}
              failed={failed()}
              onToggle={toggle}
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
                <ToolArguments tool={props.tool} directory={props.directory} />
              </span>
            </ToolControl>
          }
        >
          <strong class="tool-name" title={name()}>
            {name()}
          </strong>
          <span class="tool-files">
            <For each={props.calls}>
              {(call) => (
                <ReadFile
                  call={call}
                  directory={props.directory}
                  name={name()}
                  expanded={expanded()}
                  failures={failed()}
                  onToggle={toggle}
                />
              )}
            </For>
          </span>
        </Show>
      </div>
      <Show when={!target() && expanded()}>
        <div class="tool-card-body">
          <Show
            when={props.calls}
            fallback={<ToolSection kind="input" text={JSON.stringify(props.tool.arguments, null, 2)} />}
          >
            <For each={props.calls}>
              {(call) => (
                <ToolResult
                  call={call}
                  directory={props.directory}
                  grouped={(props.calls?.length ?? 0) > 1}
                />
              )}
            </For>
          </Show>
        </div>
      </Show>
    </div>
  );
}

function ToolSection(props: { kind: 'input' | 'output'; text: string; children?: JSX.Element }) {
  const label = () => (props.kind === 'input' ? '输入' : '输出');
  const copyLabel = () => (props.kind === 'input' ? '复制参数' : '复制结果');
  return (
    <section class={`tool-section tool-${props.kind}`} aria-label={label()}>
      <div class="tool-section-heading">
        <span>{label()}</span>
        <Button
          class="step-action"
          data-copy-output={props.kind === 'output' ? '' : undefined}
          aria-label={copyLabel()}
          title={copyLabel()}
          onClick={() => actions.copyText(props.text)}
        >
          <Icon name="copy" />
        </Button>
      </div>
      {props.children ?? <pre>{props.text}</pre>}
    </section>
  );
}

function ToolResult(props: { call: ToolCall; directory?: string; grouped: boolean }) {
  const result = () => props.call.result;
  const output = () => {
    const value = result();
    return value.kind === 'ok' ? value : undefined;
  };
  const text = () => {
    const value = result();
    return value.kind === 'ok' ? value.text : value.error;
  };
  return (
    <div class="tool-result" data-call={props.call.id}>
      <Show when={props.grouped}>
        <ToolArguments tool={props.call} directory={props.directory} />
      </Show>
      <ToolSection kind="input" text={JSON.stringify(props.call.arguments, null, 2)} />
      <ToolSection kind="output" text={text()}>
        <Show
          when={result().kind === 'ok'}
          fallback={
            <p class="tool-error" role="alert">
              {text()}
            </p>
          }
        >
          <div class="tool-output-content">
            <Show when={props.call.name === 'webfetch'} fallback={<pre>{text()}</pre>}>
              <Markdown text={text()} />
            </Show>
            <Show when={output()}>
              {(value) => (
                <>
                  <For each={value().messages}>
                    {(message) => (
                      <blockquote>
                        <span>Agent {message.session_id}</span>
                        <Markdown text={inputText(message.input)} />
                      </blockquote>
                    )}
                  </For>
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
                </>
              )}
            </Show>
          </div>
        </Show>
      </ToolSection>
    </div>
  );
}
