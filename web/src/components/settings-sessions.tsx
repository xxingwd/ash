import { Button } from '@kobalte/core/button';
import { createMemo, For } from 'solid-js';
import { actions } from '../actions';
import { facts, interactionLocked, projectName, projectRegistry, projects } from '../store';
import { Icon } from './icon';
import { rpc } from '../rpc';

export function ArchivedSessionsSettings() {
  const sessions = createMemo(() => {
    projects.version();
    return [...facts.sessions.values()]
      .filter((session) => session.archived)
      .sort((a, b) => b.created_at.localeCompare(a.created_at))
      .map((session) => session.id);
  });
  const busy = () => {
    projects.version();
    return !rpc.connected || interactionLocked();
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
                <Button
                  class="icon-button"
                  aria-label="取消归档"
                  title="取消归档"
                  disabled={busy()}
                  onClick={() => actions.setSessionMark(id, 'archived', false)}
                >
                  <Icon name="restore" />
                </Button>
                <Button
                  class="icon-button danger-text"
                  aria-label="永久删除"
                  title="永久删除"
                  disabled={busy()}
                  onClick={() => actions.deleteSession(id)}
                >
                  <Icon name="trash" />
                </Button>
              </div>
            </li>
          );
        }}
      </For>
    </ul>
  );
}
