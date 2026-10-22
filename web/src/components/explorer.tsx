import { ResourceHeader } from './resource-header';
import { Button } from '@kobalte/core/button';
import { ListCollapse } from 'lucide-solid';
import { createEffect, createMemo, createSignal, untrack, onCleanup, Show } from 'solid-js';
import { readTree } from '../workspace-api';
import { flattenTree, type TreeRow } from '../file-tree';
import type { PreviewTarget } from '../inspector';
import { FileTree } from './file-tree';
import type { BrowserState } from '../panel-state';
import { Icon, Spinner } from './icon';

export function Explorer(props: {
  directory: string;
  state: BrowserState;
  root?: string;
  active?: string;
  onOpen: (target: Extract<PreviewTarget, { kind: 'file' }>) => void;
}) {
  const [trees, setTrees] = props.state.trees;
  const [expanded, setExpanded] = props.state.expanded;
  const [pending, setPending] = createSignal(new Set<string>());
  const [error, setError] = createSignal('');
  const requests = new Map<string, AbortController>();
  onCleanup(() => requests.forEach((request) => request.abort()));
  const load = async (path: string) => {
    requests.get(path)?.abort();
    const request = new AbortController();
    requests.set(path, request);
    setPending((previous) => new Set([...previous, path]));
    try {
      const tree = await readTree(props.directory, path || props.root || '', request.signal);
      if (!request.signal.aborted) setTrees((previous) => new Map(previous).set(path, tree));
    } catch (cause) {
      if (!request.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (requests.get(path) === request) {
        requests.delete(path);
        setPending((previous) => {
          const next = new Set(previous);
          next.delete(path);
          return next;
        });
      }
    }
  };
  createEffect(() => {
    for (const path of new Set(['', ...untrack(expanded)])) void load(path);
  });
  const rows = createMemo(() => flattenTree('', (path) => trees().get(path)?.entries ?? [], expanded()));
  const toggle = (row: TreeRow) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      next.has(row.path) ? next.delete(row.path) : next.add(row.path);
      return next;
    });
    if (expanded().has(row.path) && !trees().has(row.path) && !pending().has(row.path)) void load(row.path);
  };
  const refresh = () => {
    setError('');
    for (const path of new Set(['', ...expanded()])) void load(path);
  };
  return (
    <div class="resource-pane">
      <ResourceHeader
        actions={
          <>
            <Button
              class="icon-button"
              aria-label="折叠所有文件夹"
              title="折叠所有文件夹"
              disabled={!expanded().size}
              onClick={() => setExpanded(new Set())}
            >
              <ListCollapse />
            </Button>
            <Button
              class="icon-button"
              aria-label="刷新文件列表"
              title="刷新文件列表"
              disabled={pending().size > 0}
              onClick={refresh}
            >
              <Show when={pending().has('')} fallback={<Icon name="refresh" />}>
                <Spinner />
              </Show>
            </Button>
          </>
        }
      >
        <span class="resource-path" title={props.root || props.directory}>
          {(props.root || props.directory).split('/').filter(Boolean).at(-1)}
        </span>
      </ResourceHeader>
      <Show when={error()}>
        <p class="resource-error" role="alert">
          {error()}
        </p>
      </Show>
      <Show
        when={trees().has('')}
        fallback={
          <p class="resource-empty">
            <Show when={!error()}>
              <Spinner /> 正在读取…
            </Show>
          </p>
        }
      >
        <Show when={rows().length} fallback={<p class="resource-empty">空文件夹</p>}>
          <FileTree
            rows={rows()}
            active={props.active}
            label="项目文件"
            busy={(path) => pending().has(path)}
            onToggle={toggle}
            onOpen={(row) => {
              props.onOpen({ kind: 'file', directory: props.directory, path: row.path });
            }}
          />
        </Show>
        <Show when={[...trees()].some(([path, tree]) => tree.truncated && (!path || expanded().has(path)))}>
          <p class="resource-empty">大文件夹仅显示前 1000 项。</p>
        </Show>
      </Show>
    </div>
  );
}
