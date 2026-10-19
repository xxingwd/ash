import { createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { Button } from '@kobalte/core/button';
import { actions } from '../actions';
import { editsOf, inspect } from '../inspector';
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
import { Icon, Spinner } from './icon';
import { Markdown } from './markdown';

function FileLink(props: { directory?: string; path: string; line?: number; children?: JSX.Element }) {
  return (
    <Show
      when={props.directory}
      fallback={
        <span class="tool-path" title={props.path}>
          {props.children ?? props.path}
        </span>
      }
    >
      <a
        class="tool-file"
        href={`/api/workspace/file?${new URLSearchParams({ directory: props.directory!, path: props.path })}`}
        title={`在 Explorer 中打开 ${props.path}${props.line ? `:${props.line}` : ''}`}
        onClick={(event) => {
          if (event.button || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          inspect({ kind: 'file', directory: props.directory!, path: props.path, line: props.line });
        }}
      >
        <span class="tool-file-label">{props.children ?? props.path}</span>
      </a>
    </Show>
  );
}

function ToolArguments(props: { tool: Tool; directory?: string }) {
  const arg = (key: string) => stringArg(props.tool, key);
  const pathLabel = () =>
    props.tool.name === 'read' || props.tool.name === 'edit'
      ? displayPath(arg('path') ?? '', props.directory)
      : arg('path');
  const file = () => (
    <Show when={arg('path')}>
      {(path) => (
        <FileLink directory={props.directory} path={path()} line={readLine(props.tool)}>
          {pathLabel()}
          {props.tool.name === 'read' ? readRange(props.tool) : ''}
        </FileLink>
      )}
    </Show>
  );
  return (
    <span class="tool-parameters">
      {(() => {
        switch (props.tool.name) {
          case 'bash':
          case 'shell':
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
            return file();
          case 'edit': {
            const edits = createMemo(() => editsOf(props.tool.arguments.edits));
            const changes = createMemo(() => editChanges(edits()));
            return (
              <>
                <Show when={props.directory && arg('path') && edits().length} fallback={file()}>
                  <Button
                    class="tool-file tool-diff"
                    title={`查看本次修改：${arg('path')}`}
                    onClick={(event) => {
                      event.preventDefault();
                      inspect({
                        kind: 'edit',
                        directory: props.directory!,
                        path: arg('path')!,
                        edits: edits(),
                      });
                    }}
                  >
                    <span class="tool-file-label">{pathLabel()}</span>
                  </Button>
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
          case 'webfetch': {
            const url = arg('url');
            return url && /^https?:\/\//i.test(url) ? (
              <a
                class="tool-file"
                href={url}
                target="_blank"
                rel="noopener noreferrer"
                title={displayUrl(url)}
                onClick={(event) => {
                  if (event.button || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey)
                    return;
                  event.preventDefault();
                  inspect({ kind: 'url', url });
                }}
              >
                <span class="tool-file-label">{displayUrl(url)}</span>
              </a>
            ) : (
              <span class="tool-hint" title={url}>
                {url}
              </span>
            );
          }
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

/** The same compact header is used while running and after completion. */
export function ToolDetail(props: {
  tool: Tool;
  calls?: readonly ToolCall[];
  directory?: string;
  running?: boolean;
}) {
  const [expanded, setExpanded] = createSignal(false);
  const name = () => props.tool.name.charAt(0).toUpperCase() + props.tool.name.slice(1);
  const failed = createMemo(() => props.calls?.filter((call) => call.result.kind === 'error').length ?? 0);
  const expandable = () => {
    if (failed()) return true;
    switch (props.tool.name) {
      case 'read':
      case 'write':
      case 'edit':
        return !props.directory || !stringArg(props.tool, 'path');
      case 'webfetch':
        return !/^https?:\/\//i.test(stringArg(props.tool, 'url') ?? '');
      default:
        return true;
    }
  };
  return (
    <div class="tool-card" classList={{ failed: failed() > 0 }} data-tool={props.tool.name}>
      <div class="tool-card-header">
        <Show
          when={expandable()}
          fallback={
            <strong class="tool-name" title={name()}>
              {name()}
            </strong>
          }
        >
          <Button
            class="tool-name"
            aria-label={failed() ? `${name()}，${failed()} 次工具调用失败` : undefined}
            aria-expanded={expanded()}
            title={
              failed() && !expanded()
                ? `${failed()} 次工具调用失败，展开查看详情`
                : expanded()
                  ? '收起工具详情'
                  : '展开工具详情'
            }
            onClick={() => setExpanded((value) => !value)}
          >
            {name()}
          </Button>
        </Show>
        <span class="tool-preview">
          <Show
            when={props.tool.name === 'read' && props.calls}
            fallback={<ToolArguments tool={props.tool} directory={props.directory} />}
          >
            <span class="tool-files">
              <For each={props.calls}>
                {(call) => (
                  <span class="tool-read-file" classList={{ 'tool-error': call.result.kind === 'error' }}>
                    <ToolArguments tool={call} directory={props.directory} />
                  </span>
                )}
              </For>
            </span>
          </Show>
        </span>
        <Show when={props.running}>
          <span class="tool-status" role="status" aria-label="执行中">
            <Spinner />
          </span>
        </Show>
      </div>
      <Show when={expandable() && expanded()}>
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
