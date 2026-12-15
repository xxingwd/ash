import { createDelayedLoading } from '../delayed-loading';
import { errorDetails } from '../api';
import { ResourceHeader } from './resource-header';
import { IconButton } from './icon-button';
import { Tooltip, TooltipTrigger } from './tooltip';
import { Tabs } from '@kobalte/core/tabs';
import { ToggleButton } from '@kobalte/core/toggle-button';
import { createEffect, createMemo, createSignal, on, onCleanup, Show } from 'solid-js';
import { List, FolderTree, GitBranch } from 'lucide-solid';
import { createAbortableResource } from '../resource';
import { readGit, readGitLog, type GitLog } from '../workspace-api';
import { changedTree, flattenTree } from '../file-tree';
import type { PreviewTarget } from '../inspector';
import { FileTree } from './file-tree';
import { GitHistory } from './git-history';
import type { BrowserState, GitArea } from '../panel-state';
import { Icon } from './icon';

const labels: Record<string, string> = {
  M: '修改',
  A: '新增',
  D: '删除',
  R: '重命名',
  C: '复制',
  U: '冲突',
  '?': '未跟踪',
};

function isGitArea(value: string): value is GitArea {
  return value === 'worktree' || value === 'index' || value === 'history';
}

export function Git(props: {
  directory: string;
  state: BrowserState;
  root?: string;
  active?: string;
  activeHash?: string;
  onOpen: (target: Extract<PreviewTarget, { kind: 'git' | 'commit' }>) => void;
}) {
  const [area, setArea] = props.state.area;
  const history = () => area() === 'history';
  // Counts stay accurate while browsing history, so status keeps loading independently.
  const [git, { refetch, lastValue: status }] = createAbortableResource(
    () => ({ directory: props.directory, path: props.root || '' }),
    (source, signal) => readGit(source.directory, signal, source.path),
  );
  const [historyLog, setHistoryLog] = createSignal<GitLog>();
  const [loadingLog, setLoadingLog] = createSignal(false);
  const [logFailure, setLogFailure] = createSignal<{ error: Error; append: boolean }>();
  let logRequest: AbortController | undefined;
  const requestLog = async (previous?: GitLog) => {
    if (logRequest) return;
    const request = (logRequest = new AbortController());
    setLoadingLog(true);
    setLogFailure(undefined);
    try {
      const page = await readGitLog(props.directory, previous?.next_cursor ?? null, request.signal);
      if (!request.signal.aborted)
        setHistoryLog(previous ? { ...page, commits: [...previous.commits, ...page.commits] } : page);
    } catch (cause) {
      if (!request.signal.aborted) setLogFailure({ error: errorDetails(cause), append: !!previous });
    } finally {
      if (logRequest === request) {
        logRequest = undefined;
        setLoadingLog(false);
      }
    }
  };
  const loadOlder = () => {
    const previous = historyLog();
    if (previous?.next_cursor) void requestLog(previous);
  };
  createEffect(
    on(history, (enabled) => {
      if (!enabled) return;
      if (!historyLog()) void requestLog();
      onCleanup(() => {
        logRequest?.abort();
        logRequest = undefined;
        setLoadingLog(false);
      });
    }),
  );
  const initialLoading = createDelayedLoading(() => git.loading && !status());
  const selectArea = (value: string) => {
    if (!isGitArea(value)) return;
    const leavingHistory = history() && value !== 'history';
    // A commit and a working-tree diff never share the details pane.
    if ((value === 'history') !== history()) props.state.details.clear();
    setArea(value);
    // Changes may have happened while reading history; keep counts fresh without polling.
    if (leavingHistory) void refetch();
  };
  const [list, setList] = props.state.list;
  const [collapsed, setCollapsed] = props.state.collapsed;
  const files = createMemo(() =>
    (status()?.files ?? []).filter((file) =>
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
    (status()?.files ?? []).filter((file) =>
      index ? ![' ', '?'].includes(file.index) : file.worktree !== ' ',
    ).length;
  return (
    <div class="resource-pane git-pane">
      <ResourceHeader
        actions={
          <>
            <Show when={!history()}>
              <Tooltip content={list() ? '切换为目录树' : '切换为文件列表'}>
                <TooltipTrigger
                  as={ToggleButton}
                  class="icon-button"
                  pressed={list()}
                  onChange={setList}
                  aria-label="以列表显示更改"
                >
                  <Show when={list()} fallback={<List />}>
                    <FolderTree />
                  </Show>
                </TooltipTrigger>
              </Tooltip>
            </Show>
            <IconButton
              class="icon-button"
              aria-label={history() ? '刷新提交历史' : '刷新 Git 状态'}
              tooltip={history() ? '刷新提交历史' : '刷新 Git 状态'}
              disabled={history() ? loadingLog() : git.loading}
              aria-busy={history() ? loadingLog() : git.loading}
              onClick={() => (history() ? void requestLog() : refetch())}
            >
              <Icon name="refresh" />
            </IconButton>
          </>
        }
      >
        <Tabs
          class="git-areas"
          value={area()}
          onChange={selectArea}
          onFocusIn={(event) => event.target.scrollIntoView({ block: 'nearest', inline: 'nearest' })}
        >
          <Tabs.List class="resource-switch" aria-label="Git 范围">
            <Tabs.Trigger value="worktree" aria-label="工作区">
              工作区
              <span aria-hidden="true">{count(false)}</span>
            </Tabs.Trigger>
            <Tabs.Trigger value="index" aria-label="暂存区">
              暂存区
              <span aria-hidden="true">{count(true)}</span>
            </Tabs.Trigger>
            <Tabs.Trigger value="history" aria-label="历史">
              历史
            </Tabs.Trigger>
          </Tabs.List>
        </Tabs>
      </ResourceHeader>
      <div class="resource-pane">
        <Show
          when={history()}
          fallback={
            <Show
              when={!git.error}
              fallback={
                <p class="resource-error" role="alert">
                  {git.error?.message}
                </p>
              }
            >
              <Show when={initialLoading()}>
                <p class="resource-empty" role="status">
                  正在读取 Git 状态…
                </p>
              </Show>
              <Show when={status()}>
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
                    active={props.active?.slice((status()?.root.length ?? 0) + 1)}
                    label="Git 更改"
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
                        if (next.has(row.path)) next.delete(row.path);
                        else next.add(row.path);
                        return next;
                      })
                    }
                    onOpen={(row) => {
                      props.onOpen({
                        kind: 'git',
                        directory: props.directory,
                        path: `${status()!.root}/${row.path}`,
                        staged: area() === 'index',
                      });
                    }}
                  />
                </Show>
              </Show>
            </Show>
          }
        >
          <GitHistory
            commits={historyLog()?.commits ?? []}
            loading={loadingLog()}
            loaded={historyLog() !== undefined}
            error={logFailure()?.error}
            hasNext={!!historyLog()?.next_cursor}
            onRetry={() => (logFailure()?.append ? loadOlder() : void requestLog())}
            active={props.activeHash}
            onOpen={(commit) =>
              props.onOpen({
                kind: 'commit',
                directory: props.directory,
                hash: commit.hash,
                subject: commit.subject,
              })
            }
            onEndReached={loadOlder}
          />
        </Show>
      </div>
    </div>
  );
}
