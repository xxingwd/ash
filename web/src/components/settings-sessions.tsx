import { IconButton } from './icon-button';
import { createMemo, For } from 'solid-js';
import { actions } from '../actions';
import { recentActivityOrder } from '../session-order';
import { facts, header, sessionInteractionLocked, projectName, projectRegistry, projects } from '../store';
import { Icon } from './icon';
import { rpc } from '../rpc';
import { setDeleteSessionTarget } from '../overlays';

export function ArchivedSessionsSettings() {
  const sessions = createMemo(() => {
    projects.version();
    return [...facts.sessions.values()]
      .filter((session) => session.archived)
      .sort(recentActivityOrder)
      .map((session) => session.id);
  });
  const busy = (id: string) => {
    header.version();
    return !rpc.connected || sessionInteractionLocked(id);
  };
  return (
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
  );
}
