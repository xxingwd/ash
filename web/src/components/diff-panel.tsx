import { ResourceHeader } from './resource-header';
import { Button } from '@kobalte/core/button';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { Show, lazy, createSignal, type JSX } from 'solid-js';
import { Columns2, Rows2 } from 'lucide-solid';
import { createAbortableResource } from '../resource';
import { readDiff } from '../workspace-api';
import type { ResourceView } from '../detail-state';
import type { PreviewTarget } from '../inspector';
import { copyText } from '../clipboard';
import { ResourceTitle } from './resource-title';
import { Icon, Spinner } from './icon';
import type { DiffChanges } from './diff-viewer';

const Diff = lazy(() => import('./diff-viewer').then((module) => ({ default: module.DiffViewer })));

/** Git differences and immutable tool replacements share one independent diff surface. */
export function DiffPanel(props: {
  target: Extract<PreviewTarget, { kind: 'git' | 'edit' }>;
  navigation?: JSX.Element;
  view: ResourceView;
}) {
  const [result, { refetch }] = createAbortableResource(() => props.target, readDiff);
  const [split, setSplit] = props.view.split;
  const [changes, setChanges] = createSignal<DiffChanges>();
  const text = () => (result.error ? '' : (result()?.diff ?? ''));
  return (
    <div class="resource-pane diff-pane">
      <ResourceHeader
        actions={
          <>
            {props.navigation}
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
            <Show when={props.target.kind === 'git'}>
              <Button
                class="icon-button"
                disabled={result.loading}
                aria-label="刷新预览"
                title="刷新预览"
                onClick={() => refetch()}
              >
                <Icon name="refresh" />
              </Button>
            </Show>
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
              : props.target.staged
                ? '暂存区差异'
                : '工作区差异'
          }
        >
          {props.target.kind === 'edit' ? '本次修改' : props.target.staged ? '暂存' : '工作区'}
        </span>
      </ResourceHeader>
      <Show
        when={!result.error}
        fallback={
          <p class="resource-error" role="alert">
            {result.error?.message}
          </p>
        }
      >
        <Show
          when={result()}
          fallback={
            <p class="resource-empty">
              <Spinner /> 正在读取差异…
            </p>
          }
        >
          <Diff
            position={props.view.scroll}
            text={text()}
            style={split() ? 'split' : 'unified'}
            onChanges={setChanges}
          />
        </Show>
      </Show>
    </div>
  );
}
