import { Button } from '@kobalte/core/button';
import { IconButton } from './icon-button';
import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import { actions } from '../actions';
import { recentActivityOrder } from '../session-order';
import {
  archives,
  facts,
  header,
  directoryMutationBlocked,
  projectName,
  projectRegistry,
  projects,
} from '../store';
import { Icon } from './icon';
import { rpc } from '../rpc';
import type { Session } from '../protocol';
import { createDelayedLoading } from '../delayed-loading';
import { setDeleteSessionTarget } from '../overlays';

export function ArchivedSessionsSettings() {
  const [archived, setArchived] = createSignal<readonly Session[]>();
  const [pending, setPending] = createSignal(true);
  const [error, setError] = createSignal('');
  const [attempt, setAttempt] = createSignal(0);
  const loading = createDelayedLoading(pending);
  createEffect(() => {
    archives.version();
    attempt();
    if (rpc.identity() === undefined) return;
    setPending(true);
    setError('');
    let active = true;
    onCleanup(() => {
      active = false;
    });
    void rpc
      .call<Session[]>('session/archived')
      .then((rows) => {
        if (!active) return;
        for (const row of rows) facts.putSession(row);
        setArchived(rows);
        setPending(false);
        projects.publish();
      })
      .catch((error: unknown) => {
        if (active) {
          setError(error instanceof Error ? error.message : String(error));
          setPending(false);
        }
      });
  });
  const sessions = createMemo(() => {
    projects.version();
    return [...(archived() ?? [])]
      .filter((session) => facts.sessions.get(session.id)?.archived)
      .sort(recentActivityOrder)
      .map((session) => session.id);
  });
  const busy = (id: string) => {
    header.version();
    return !rpc.connected || directoryMutationBlocked(id);
  };
  return (
    <div aria-busy={pending()}>
      <Show when={loading()}>
        <p class="settings-empty" role="status">
          正在读取归档会话…
        </p>
      </Show>
      <Show when={error()}>
        <p class="form-error" role="alert">
          {error()}
        </p>
        <Button class="secondary-button" type="button" onClick={() => setAttempt((value) => value + 1)}>
          重试
        </Button>
      </Show>
      <Show when={archived()}>
        <ul class="archived-sessions" aria-label="归档会话">
          <For each={sessions()} fallback={<li class="settings-empty">暂无归档会话</li>}>
            {(id) => {
              const initial = facts.sessions.get(id)!;
              const session = createMemo(() => {
                projects.version();
                return facts.sessions.get(id) ?? initial;
              });
              const project = () => {
                projects.version();
                return projectRegistry.get(session().project_id);
              };
              return (
                <li class="archived-session" data-session={id}>
                  <div class="archived-session-info">
                    <strong>{session().title || '新会话'}</strong>
                    <span title={project()?.directory}>
                      {project() ? projectName(project()!) : '项目'}
                      {session().parent_id ? ` · 子 Agent ${session().name}` : ''}
                    </span>
                  </div>
                  <div class="archived-session-actions">
                    <IconButton
                      portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                      class="icon-button"
                      aria-label="取消归档"
                      tooltip="取消归档"
                      disabled={busy(id)}
                      onClick={() => actions.setSessionArchived(id, false)}
                    >
                      <Icon name="restore" />
                    </IconButton>
                    <IconButton
                      portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                      class="icon-button danger-text"
                      aria-label="永久删除"
                      tooltip="永久删除"
                      disabled={busy(id)}
                      onClick={(event) =>
                        setDeleteSessionTarget({
                          id,
                          title: session().title || '新会话',
                          returnFocus: event.currentTarget,
                        })
                      }
                    >
                      <Icon name="trash" />
                    </IconButton>
                  </div>
                </li>
              );
            }}
          </For>
        </ul>
      </Show>
    </div>
  );
}
