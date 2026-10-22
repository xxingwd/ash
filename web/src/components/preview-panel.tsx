import { ResourceHeader } from './resource-header';
import { ScrollArea } from './scroll-area';
import { Button } from '@kobalte/core/button';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Show, lazy, createSignal, type JSX } from 'solid-js';
import { Globe } from 'lucide-solid';
import { createAbortableResource } from '../resource';
import { readFile } from '../workspace-api';
import type { ResourceView } from '../detail-state';
import { type PreviewTarget } from '../inspector';
import { copyText } from '../clipboard';
import { displayUrl } from '../tool-display';
import { Markdown } from './markdown';
import { Icon, Spinner } from './icon';
import { ResourceTitle } from './resource-title';

const Source = lazy(() => import('./file-viewer').then((module) => ({ default: module.FileViewer })));

function FileContent(props: {
  target: Extract<PreviewTarget, { kind: 'file' }>;
  navigation?: JSX.Element;
  view?: ResourceView;
}) {
  const [result, { refetch }] = createAbortableResource(() => props.target, readFile);
  const [reading, setReading] = props.view?.reading ?? createSignal(true);
  const text = () => (result.error ? '' : (result()?.text ?? ''));
  return (
    <>
      <ResourceHeader
        actions={
          <>
            {props.navigation}
            <Show when={/\.(md|markdown|html?)$/i.test(props.target.path)}>
              <ToggleButton
                class="icon-button"
                title={reading() ? '查看源码' : '阅读预览'}
                pressed={reading()}
                onChange={setReading}
                aria-label={/\.html?$/i.test(props.target.path) ? '切换 HTML 预览' : '切换 Markdown 预览'}
              >
                <Icon name={reading() ? 'code' : 'file'} />
              </ToggleButton>
            </Show>
            <Button
              class="icon-button"
              disabled={result.loading}
              aria-label="刷新预览"
              title="刷新预览"
              onClick={() => refetch()}
            >
              <Icon name="refresh" />
            </Button>
            <Button
              class="icon-button"
              disabled={!text()}
              aria-label="复制预览内容"
              title="复制预览内容"
              onClick={() => copyText(text())}
            >
              <Icon name="copy" />
            </Button>
          </>
        }
      >
        <ResourceTitle directory={props.target.directory} path={props.target.path} />
      </ResourceHeader>
      <Show when={!result.error} fallback={<p class="resource-error">{result.error?.message}</p>}>
        <Show
          when={result()}
          fallback={
            <p class="resource-empty">
              <Spinner /> 正在读取…
            </p>
          }
          keyed
        >
          {(file) => (
            <Show
              when={file.text !== null}
              fallback={
                <Show when={file.image} fallback={<p class="resource-empty">二进制文件暂不支持预览。</p>}>
                  {(image) => (
                    <ScrollArea
                      position={props.view?.scroll}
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
                    position={props.view?.scroll}
                    text={text()}
                    path={props.target.path}
                    line={props.target.line}
                  />
                }
              >
                <Show
                  when={/\.html?$/i.test(props.target.path)}
                  fallback={
                    <ScrollArea
                      position={props.view?.scroll}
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
      </Show>
    </>
  );
}

export function PreviewPanel(props: {
  target: Extract<PreviewTarget, { kind: 'file' | 'url' }>;
  navigation?: JSX.Element;
  view?: ResourceView;
}) {
  return (
    <div class="resource-pane">
      <Show
        when={props.target.kind === 'url' ? props.target : undefined}
        fallback={
          <Show when={props.target.kind === 'file' ? props.target : undefined}>
            {(target) => <FileContent target={target()} navigation={props.navigation} view={props.view} />}
          </Show>
        }
      >
        {(target) => (
          <>
            <ResourceHeader>
              <Globe />
              <span class="resource-path" title={displayUrl(target().url)}>
                {displayUrl(target().url)}
              </span>
            </ResourceHeader>
            <iframe
              class="web-preview"
              title={`网页预览：${displayUrl(target().url)}`}
              src={target().url}
              sandbox="allow-scripts allow-forms"
              referrerPolicy="no-referrer"
            />
          </>
        )}
      </Show>
    </div>
  );
}
