import { ResourceHeader } from './resource-header';
import { IconButton } from './icon-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Show, createEffect, createMemo, createSignal, type JSX } from 'solid-js';
import { Columns2, GitCommitHorizontal, Rows2 } from 'lucide-solid';
import { createPreviewResource } from '../preview-resource';
import { readDiff } from '../workspace-api';
import type { ResourceView } from '../detail-state';
import type { PreviewTarget } from '../inspector';
import { copyText } from '../clipboard';
import { ResourceTitle } from './resource-title';
import { Icon } from './icon';
import { DiffViewer, type DiffChanges } from './diff-viewer';

/** Git differences and immutable tool replacements share one independent diff surface. */
export function DiffPanel(props: {
  target: Extract<PreviewTarget, { kind: 'git' | 'edit' | 'commit' }>;
  navigation?: JSX.Element;
  view: ResourceView;
}) {
  const {
    value: lastValue,
    error,
    pending,
    initialLoading,
    refetch,
  } = createPreviewResource(() => props.target, readDiff);
  const [split, setSplit] = props.view.split;
  const [changes, setChanges] = createSignal<DiffChanges>();
  const text = createMemo(() => lastValue()?.diff ?? '');
  createEffect(() => {
    if (error() || lastValue()) props.view.ready[1](true);
  });
  return (
    <div class="resource-pane diff-pane" data-kind={props.target.kind}>
      <ResourceHeader
        actions={
          <>
            {props.navigation}
            <Tooltip content={split() ? '切换为统一差异' : '切换为并排差异'}>
              <TooltipTrigger
                as={ToggleButton}
                class="icon-button"
                pressed={split()}
                onChange={setSplit}
                aria-label="并排显示差异"
              >
                <Show when={split()} fallback={<Columns2 />}>
                  <Rows2 />
                </Show>
              </TooltipTrigger>
            </Tooltip>
            <Show when={props.target.kind !== 'edit'}>
              <IconButton
                class="icon-button"
                disabled={pending()}
                aria-label="刷新预览"
                tooltip="刷新预览"
                onClick={() => refetch()}
              >
                <Icon name="refresh" />
              </IconButton>
            </Show>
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
        {props.target.kind === 'commit' ? (
          <>
            <GitCommitHorizontal />
            <span class="resource-title" title={`${props.target.hash} ${props.target.subject}`}>
              <span class="commit-hash">{props.target.hash.slice(0, 7)}</span>
              <span class="resource-filename">{props.target.subject || '(无提交说明)'}</span>
            </span>
          </>
        ) : (
          <ResourceTitle directory={props.target.directory} path={props.target.path} />
        )}
        <Show when={changes()}>
          {(count) => (
            <Show when={count().additions || count().deletions}>
              <span
                class="diff-summary"
                aria-label={`新增 ${count().additions} 行，删除 ${count().deletions} 行`}
              >
                <span>+{count().additions}</span>
                <span>−{count().deletions}</span>
              </span>
            </Show>
          )}
        </Show>
        <span
          class="resource-kind"
          title={
            props.target.kind === 'edit'
              ? '仅显示本次工具调用的替换片段'
              : props.target.kind === 'commit'
                ? '提交差异（相对第一个父提交）'
                : props.target.staged
                  ? '暂存区差异'
                  : '工作区差异'
          }
        >
          {props.target.kind === 'edit'
            ? '本次修改'
            : props.target.kind === 'commit'
              ? '提交'
              : props.target.staged
                ? '暂存'
                : '工作区'}
        </span>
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
          正在读取差异…
        </p>
      </Show>
      <Show when={lastValue()}>
        <Show
          when={props.target.kind === 'commit' && !text()}
          fallback={
            <DiffViewer
              position={props.view.scroll}
              text={text()}
              style={split() ? 'split' : 'unified'}
              onChanges={setChanges}
            />
          }
        >
          <p class="resource-empty">该提交没有文本差异。</p>
        </Show>
      </Show>
    </div>
  );
}
