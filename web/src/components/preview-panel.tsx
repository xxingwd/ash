import { ScrollArea } from './scroll-area';
import { Button } from '@kobalte/core/button';
import { Link } from '@kobalte/core/link';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Show, lazy, createSignal, createEffect, type JSX } from 'solid-js';
import { ExternalLink, Globe, Columns2, Rows2 } from 'lucide-solid';
import { createAbortableResource } from '../resource';
import { readPreview } from '../workspace-api';
import { type PreviewTarget } from '../inspector';
import { copyText } from '../clipboard';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { FileIcon } from './file-icon';

const Diff = lazy(() => import('./diff-viewer').then((module) => ({ default: module.DiffViewer })));

const Source = lazy(() => import('./file-viewer').then((module) => ({ default: module.FileViewer })));

function FileContent(props: {
  target: Exclude<PreviewTarget, { kind: 'url' }>;
  active: boolean;
  navigation?: JSX.Element;
}) {
  const [result, { refetch }] = createAbortableResource(() => props.target, readPreview);
  const [reading, setReading] = createSignal(true);
  const [split, setSplit] = createSignal(false);
  createEffect(() => {
    props.target;
    if (props.active) setReading(true);
  });
  const text = () => {
    if (result.error) return '';
    const value = result();
    return value ? ('diff' in value ? value.diff : (value.text ?? '')) : '';
  };
  return (
    <>
      <div class="resource-toolbar">
        {props.navigation}
        <FileIcon name={props.target.path.split('/').at(-1) ?? ''} />
        <span class="resource-title" title={props.target.path}>
          <span class="resource-directory">
            {relativePath(props.target).split('/').slice(0, -1).join('/')}
            {relativePath(props.target).includes('/') ? '/' : ''}
          </span>
          <span class="resource-filename">{props.target.path.split('/').at(-1)}</span>
        </span>
        <Show when={props.target.kind !== 'file'}>
          <span
            class="resource-kind"
            title={
              props.target.kind === 'edit'
                ? '工具调用中的替换片段'
                : 'staged' in props.target && props.target.staged
                  ? '暂存区差异'
                  : '工作区差异'
            }
          >
            {props.target.kind === 'edit'
              ? '编辑'
              : 'staged' in props.target && props.target.staged
                ? '暂存'
                : '工作区'}
          </span>
        </Show>
        <Show when={props.target.kind !== 'file'}>
          <ToggleButton
            class="icon-button"
            pressed={split()}
            onChange={setSplit}
            aria-label="并排显示差异"
            title={split() ? '切换为统一差异' : '切换为并排差异'}
          >
            <Show when={split()} fallback={<Columns2 />}>
              <Rows2 />
            </Show>
          </ToggleButton>
        </Show>
        <Show when={props.target.kind === 'file' && /\.(md|markdown|html?)$/i.test(props.target.path)}>
          <ToggleButton
            class="copy-button"
            pressed={reading()}
            onChange={setReading}
            aria-label={/\.html?$/i.test(props.target.path) ? '切换 HTML 预览' : '切换 Markdown 预览'}
          >
            {reading() ? '源码' : '阅读'}
          </ToggleButton>
        </Show>
        <Button class="icon-button" disabled={result.loading} aria-label="刷新预览" onClick={() => refetch()}>
          <Icon name="refresh" />
        </Button>
        <Button
          class="icon-button"
          disabled={!text()}
          aria-label="复制预览内容"
          onClick={() => copyText(text())}
        >
          <Icon name="copy" />
        </Button>
      </div>
      <Show
        when={!result.loading || result()}
        fallback={
          <p class="resource-empty">
            <Spinner /> 正在读取…
          </p>
        }
      >
        <Show when={!result.error} fallback={<p class="resource-error">{result.error?.message}</p>}>
          <Show
            when={result()}
            fallback={
              <p class="resource-empty">
                <Spinner /> 正在读取…
              </p>
            }
          >
            {(data) => {
              const file = () => {
                const value = data();
                return 'text' in value ? value : undefined;
              };
              return (
                <Show
                  when={file()}
                  keyed
                  fallback={<Diff text={text()} style={split() ? 'split' : 'unified'} />}
                >
                  {(file) => (
                    <Show
                      when={file.text !== null}
                      fallback={
                        <Show
                          when={file.image}
                          fallback={<p class="resource-empty">二进制文件暂不支持预览。</p>}
                        >
                          {(image) => (
                            <ScrollArea
                              class="image-preview resource-scroll"
                              tabIndex={0}
                              aria-label="图片预览"
                            >
                              <img src={String(image())} alt={props.target.path} />
                            </ScrollArea>
                          )}
                        </Show>
                      }
                    >
                      <Show
                        when={reading() && /\.(md|markdown|html?)$/i.test(props.target.path)}
                        fallback={
                          <Source
                            text={text()}
                            path={props.target.path}
                            line={props.target.kind === 'file' ? props.target.line : undefined}
                          />
                        }
                      >
                        <Show
                          when={/\.html?$/i.test(props.target.path)}
                          fallback={
                            <ScrollArea
                              class="markdown-preview resource-scroll"
                              tabIndex={0}
                              aria-label="Markdown 预览"
                            >
                              <Markdown text={text()} directory={props.target.directory} />
                            </ScrollArea>
                          }
                        >
                          <iframe
                            class="web-preview html-preview"
                            title={`HTML 预览：${props.target.path}`}
                            srcdoc={text()}
                            sandbox="allow-scripts allow-forms"
                            referrerPolicy="no-referrer"
                          />
                        </Show>
                      </Show>
                    </Show>
                  )}
                </Show>
              );
            }}
          </Show>
        </Show>
      </Show>
    </>
  );
}
function relativePath(target: Exclude<PreviewTarget, { kind: 'url' }>) {
  const prefix = `${target.directory.replace(/\/$/, '')}/`;
  return target.path.startsWith(prefix) ? target.path.slice(prefix.length) : target.path;
}

export function PreviewPanel(props: { target: PreviewTarget; active: boolean; navigation?: JSX.Element }) {
  return (
    <div class="resource-pane preview-pane">
      <Show
        when={props.target.kind === 'url' ? props.target : undefined}
        fallback={
          <Show when={props.target.kind !== 'url' ? props.target : undefined}>
            {(target) => (
              <FileContent target={target()} active={props.active} navigation={props.navigation} />
            )}
          </Show>
        }
      >
        {(target) => (
          <>
            <div class="resource-toolbar">
              <Globe />
              <span class="resource-path" title={target().url}>
                {target().url}
              </span>
              <Link
                href={target().url}
                target="_blank"
                rel="noopener noreferrer"
                class="icon-button"
                aria-label="在浏览器打开网页"
              >
                <ExternalLink />
              </Link>
            </div>
            <iframe
              class="web-preview"
              title={`网页预览：${target().url}`}
              src={target().url}
              sandbox="allow-scripts allow-forms"
              referrerPolicy="no-referrer"
            />
            <p class="preview-footnote">网站若禁止嵌入，可从右上角在浏览器打开。</p>
          </>
        )}
      </Show>
    </div>
  );
}
