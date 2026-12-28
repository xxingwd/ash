import { createSignal } from 'solid-js';
import type { SessionWorkspace } from '../session-workspace';
import type { Project } from '../protocol';
import type { RowMenuAction } from './context-menu';
import { copyText } from '../clipboard';
import { writeProject } from '../projects';
import { toast } from './feedback';
import { boardPath, boardProjectPath, projectPath } from '../navigation';

export function createProjectMenu(
  workspace: SessionWorkspace,
  cleanup: (project: Project, focus: HTMLElement | null) => void,
) {
  const [busy, setBusy] = createSignal(false);
  const unavailable = () => busy() || workspace.orderBusy() || !workspace.ready();
  async function remove(project: Project) {
    if (unavailable()) return;
    setBusy(true);
    const epoch = workspace.rpc.identity();
    try {
      await writeProject(workspace.rpc, { kind: 'archive', project_id: project.id });
      if (workspace.rpc.identity() === epoch && workspace.project()?.id === project.id)
        workspace.open(workspace.board() ? boardPath() : '/');
    } catch (issue) {
      toast(String(issue));
    } finally {
      setBusy(false);
    }
  }
  return (project: Project): RowMenuAction[] => {
    const rows = workspace.projects().filter((row) => !row.archived);
    const index = rows.findIndex(({ id }) => id === project.id);
    const disabled = unavailable() || index < 0;
    return [
      {
        id: 'new',
        label: '新建会话',
        disabled,
        run: () => workspace.open(workspace.board() ? boardProjectPath(project.id) : projectPath(project.id)),
      },
      {
        id: 'move-up',
        label: '上移项目',
        disabled: disabled || index <= 0,
        run: () => void workspace.reorderProject(project.id, rows[index - 1]?.id ?? null),
      },
      {
        id: 'move-down',
        label: '下移项目',
        disabled: disabled || index >= rows.length - 1,
        run: () => void workspace.reorderProject(project.id, rows[index + 2]?.id ?? null),
      },
      {
        id: 'worktrees',
        label: '清理工作树',
        disabled,
        run: (focus) => cleanup(project, focus),
      },
      {
        id: 'copy-path',
        label: '复制项目路径',
        disabled: false,
        run: () => void copyText(project.directory),
      },
      { id: 'remove', label: '移出项目列表', disabled, run: () => void remove(project) },
    ];
  };
}
