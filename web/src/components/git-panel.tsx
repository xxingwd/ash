import { Button } from '@kobalte/core/button';
import { Tabs } from '@kobalte/core/tabs';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { createSignal, createMemo, Show, type JSX } from 'solid-js';
import { List, FolderTree, GitBranch } from 'lucide-solid';
import { createAbortableResource } from '../resource';
import { readGit } from '../workspace-api';
import { changedTree, flattenTree } from '../file-tree';
import type { PreviewTarget } from '../inspector';
import { FileTree } from './file-tree';
import { Icon, Spinner } from './icon';

const labels: Record<string, string> = {
  M: '修改',
  A: '新增',
  D: '删除',
  R: '重命名',
  C: '复制',
  U: '冲突',
  '?': '未跟踪',
};

export function GitPanel(props: {
  directory: string;
  root?: string;
  active?: string;
  onOpen: (target: Extract<PreviewTarget, { kind: 'git' }>) => void;
  children: (tree: JSX.Element) => JSX.Element;
}) {
  const [git, { refetch }] = createAbortableResource(
    () => ({ directory: props.directory, path: props.root || '' }),
    (source, signal) => readGit(source.directory, signal, source.path),
  );
  const [area, setArea] = createSignal('worktree');
  const [list, setList] = createSignal(false);
  const [collapsed, setCollapsed] = createSignal(new Set<string>());
  const files = createMemo(() =>
    git.error
      ? []
      : (git()?.files ?? []).filter((file) =>
          area() === 'index' ? ![' ', '?'].includes(file.index) : file.worktree !== ' ',
        ),
  );
  const byPath = createMemo(() => new Map(files().map((file) => [file.path, file])));
  const tree = createMemo(() => changedTree(files().map((file) => file.path)));
  const rows = createMemo(() =>
    list()
      ? files().map((file) => ({
          name: file.path,
          path: file.path,
          directory: false,
          symlink: false,
          depth: 0,
          expanded: false,
        }))
      : flattenTree(
          '',
          (path) => tree().children.get(path) ?? [],
          new Set(tree().directories.filter((path) => !collapsed().has(path))),
        ),
  );
  const count = (index: boolean) =>
    (git()?.files ?? []).filter((file) => (index ? ![' ', '?'].includes(file.index) : file.worktree !== ' '))
      .length;
  return (
    <div class="resource-pane git-pane">
      <div class="resource-toolbar">
        <Tabs value={area()} onChange={setArea}>
          <Tabs.List class="resource-switch" aria-label="Git 差异范围">
            <Tabs.Trigger value="worktree" aria-label="工作区">
              工作区{' '}
              <span class="resource-count" aria-hidden="true">
                {count(false)}
              </span>
            </Tabs.Trigger>
            <Tabs.Trigger value="index" aria-label="暂存区">
              暂存区{' '}
              <span class="resource-count" aria-hidden="true">
                {count(true)}
              </span>
            </Tabs.Trigger>
          </Tabs.List>
        </Tabs>
        <ToggleButton
          class="icon-button git-view-toggle"
          pressed={list()}
          onChange={setList}
          aria-label="以列表显示更改"
          title={list() ? '切换为目录树' : '切换为文件列表'}
        >
          <Show when={list()} fallback={<List />}>
            <FolderTree />
          </Show>
        </ToggleButton>
        <Button
          class="icon-button"
          aria-label="刷新 Git 状态"
          title="刷新 Git 状态"
          disabled={git.loading}
          onClick={() => refetch()}
        >
          <Show when={git.loading} fallback={<Icon name="refresh" />}>
            <Spinner />
          </Show>
        </Button>
      </div>
      {props.children(
        <div class="resource-pane git-tree-body">
          <Show
            when={!git.error}
            fallback={
              <p class="resource-error" role="alert">
                {git.error?.message}
              </p>
            }
          >
            <Show
              when={git()}
              fallback={
                <p class="resource-empty">
                  <Spinner /> 正在读取 Git…
                </p>
              }
            >
              <Show
                when={files().length}
                fallback={
                  <div class="resource-blank">
                    <GitBranch />
                    <span>{area() === 'index' ? '暂存区为空' : '工作区没有更改'}</span>
                  </div>
                }
              >
                <FileTree
                  rows={rows()}
                  active={props.active?.slice((git()?.root.length ?? 0) + 1)}
                  label="Git 更改"
                  rowClass="git-entry"
                  status={(path) => {
                    const file = byPath().get(path);
                    if (!file) return;
                    const code = area() === 'index' ? file.index : file.worktree;
                    return {
                      code,
                      label: `${labels[code] ?? code}${file.previous ? ` · ${file.previous} → ${file.path}` : ''}`,
                    };
                  }}
                  onToggle={(row) =>
                    setCollapsed((previous) => {
                      const next = new Set(previous);
                      next.has(row.path) ? next.delete(row.path) : next.add(row.path);
                      return next;
                    })
                  }
                  onOpen={(row) => {
                    props.onOpen({
                      kind: 'git',
                      directory: props.directory,
                      path: `${git()!.root}/${row.path}`,
                      staged: area() === 'index',
                    });
                  }}
                />
              </Show>
            </Show>
          </Show>
        </div>,
      )}
    </div>
  );
}
