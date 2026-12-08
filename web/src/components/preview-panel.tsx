import { ResourceHeader } from './resource-header';
import { ScrollArea } from './scroll-area';
import { IconButton } from './icon-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Show, createEffect, createMemo, createSignal, on, type JSX } from 'solid-js';
import { createPreviewResource } from '../preview-resource';
import { readFile } from '../workspace-api';
import type { ResourceView } from '../detail-state';
import { type PreviewTarget } from '../inspector';
import { copyText } from '../clipboard';
import { displayUrl } from '../tool-display';
import { Markdown } from './markdown';
import { Icon } from './icon';
import { ResourceTitle } from './resource-title';
import { FileViewer } from './file-viewer';
import { FileDownload } from './file-download';

function FileContent(props: {
  target: Extract<PreviewTarget, { kind: 'file' }>;
  navigation?: JSX.Element;
  view: ResourceView;
}) {
  const {
    value: lastValue,
    error,
    pending,
    initialLoading,
    refetch,
  } = createPreviewResource(() => props.target, readFile);
  const [reading, setReading] = props.view.reading;
  const [imageError, setImageError] = createSignal(false);
  createEffect(
    on(
      () => lastValue()?.image,
      () => setImageError(false),
    ),
  );
  const text = createMemo(() => lastValue()?.text ?? '');
  createEffect(() => {
    const file = lastValue();
    if (error() || (file && !file.image)) props.view.ready[1](true);
  });
  return (
    <>
      <ResourceHeader
        actions={
          <>
            {props.navigation}
            <FileDownload directory={props.target.directory} path={props.target.path} />
            <Show when={/\.(md|markdown|html?)$/i.test(props.target.path)}>
              <Tooltip content={reading() ? '查看源码' : '阅读预览'}>
                <TooltipTrigger
                  as={ToggleButton}
                  class="icon-button"
                  pressed={reading()}
                  onChange={setReading}
                  aria-label={/\.html?$/i.test(props.target.path) ? '切换 HTML 预览' : '切换 Markdown 预览'}
                >
                  <Icon name={reading() ? 'code' : 'file'} />
                </TooltipTrigger>
              </Tooltip>
            </Show>
            <IconButton
              class="icon-button"
              disabled={pending()}
              aria-label="刷新预览"
              tooltip="刷新预览"
              onClick={() => refetch()}
            >
              <Icon name="refresh" />
            </IconButton>
            <IconButton
              class="icon-button"
              disabled={!text()}
              aria-label="复制预览内容"
              tooltip="复制预览内容"
              onClick={() => copyText(text())}
            >
              <Icon name="copy" />
            </IconButton>
          </>
        }
      >
        <ResourceTitle directory={props.target.directory} path={props.target.path} />
      </ResourceHeader>
      <Show when={error()}>
        {(failure) => (
          <p class="resource-error" role="alert">
            {failure().message}
          </p>
        )}
      </Show>
      <Show when={initialLoading()}>
        <p class="resource-empty" role="status">
          正在读取文件…
        </p>
      </Show>
      <Show when={lastValue()}>
        {(file) => (
          <Show
            when={file().text !== null}
            fallback={
              <Show
                when={file().image}
                fallback={<p class="resource-empty">二进制文件暂不支持预览，请下载查看。</p>}
              >
                {(image) => (
                  <ScrollArea
                    position={props.view.scroll}
                    class="image-preview resource-scroll"
                    tabIndex={0}
                    aria-label="图片预览"
                  >
                    <img
                      src={String(image())}
                      alt={props.target.path}
                      hidden={imageError()}
                      onLoad={() => props.view.ready[1](true)}
                      onError={() => {
                        setImageError(true);
                        props.view.ready[1](true);
                      }}
                    />
                    <Show when={imageError()}>
                      <p class="resource-error">图片无法预览，请下载查看。</p>
                    </Show>
                  </ScrollArea>
                )}
              </Show>
            }
          >
            <Show
              when={reading() && /\.(md|markdown|html?)$/i.test(props.target.path)}
              fallback={
                <FileViewer
                  position={props.view.scroll}
                  text={text()}
                  path={props.target.path}
                  line={props.view.line[0]()}
                />
              }
            >
              <Show
                when={/\.html?$/i.test(props.target.path)}
                fallback={
                  <ScrollArea
                    position={props.view.scroll}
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
    </>
  );
}

export function PreviewPanel(
  props: (
    | { target: Extract<PreviewTarget, { kind: 'file' }>; view: ResourceView }
    | { target: Extract<PreviewTarget, { kind: 'url' }>; view?: never }
  ) & { navigation?: JSX.Element },
) {
  return (
    <div class="resource-pane">
      <Show
        when={props.target.kind === 'url' ? props.target : undefined}
        fallback={
          <Show
            when={
              props.target.kind === 'file' && props.view
                ? { target: props.target, view: props.view }
                : undefined
            }
          >
            {(file) => (
              <FileContent target={file().target} navigation={props.navigation} view={file().view} />
            )}
          </Show>
        }
      >
        {(target) => (
          <>
            <ResourceHeader>
              <Icon name="web" />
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
