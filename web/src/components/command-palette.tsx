import { Dialog } from '@kobalte/core/dialog';
import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import {
  restoreOverlayFocus,
  commandPaletteOpen,
  setCommandPaletteOpen,
  openSettings,
  openProjectDialog,
} from '../overlays';
import { ui, header, projects, projectName, sessionsFor } from '../store';
import { actions } from '../actions';
import { toggleSide } from '../layout';
import { toggleTerminal, newTerminal } from '../terminal-state';
import { primaryKey } from '../workspace-shortcuts';
import { Icon } from './icon';

type Command = {
  id: string;
  label: string;
  detail: string;
  keys?: string;
  keywords?: string;
  disabled?: boolean;
  run: () => void;
};

export function CommandPalette() {
  const [query, setQuery] = createSignal('');
  const [selected, setSelected] = createSignal(0);
  let input!: HTMLInputElement;
  let returnFocus: HTMLElement | null = null;
  let executing = false;
  const commands = createMemo<Command[]>(() => {
    header.version();
    projects.version();
    const project = ui.project;
    const hasProject = !!project;
    const canAct =
      !!ui.session && ui.ready && !ui.view?.active_message_id && !ui.view?.queued && !ui.actionBusy;
    return [
      {
        id: 'new-session',
        label: '新建会话',
        detail: '在当前项目中开始新的会话',
        keys: 'Alt N',
        disabled: !hasProject || ui.navigationBusy,
        run: () => project && actions.newDraft(project),
      },
      { id: 'open-project', label: '打开项目', detail: '添加项目目录', run: openProjectDialog },
      {
        id: 'settings',
        label: '全局设置',
        detail: '设置与偏好',
        keywords: 'settings',
        keys: `${primaryKey} ,`,
        run: () => openSettings(),
      },
      {
        id: 'models',
        label: '管理模型与供应商',
        detail: '添加供应商、拉取和配置模型',
        keywords: 'models provider',
        run: () => openSettings('models'),
      },
      {
        id: 'extensions',
        label: '管理扩展',
        detail: 'MCP 服务与技能',
        keywords: 'extensions skills',
        run: () => openSettings('extensions'),
      },
      {
        id: 'appearance',
        label: '外观设置',
        detail: '亮色、暗色与跟随系统',
        keywords: 'theme',
        run: () => openSettings('appearance'),
      },
      {
        id: 'shortcuts',
        label: '键盘快捷键',
        detail: '查看快捷键',
        keywords: 'keyboard',
        run: () => openSettings('shortcuts'),
      },
      {
        id: 'archived',
        label: '归档会话',
        detail: '取消归档或永久删除会话',
        keywords: 'archive',
        run: () => openSettings('archived'),
      },
      {
        id: 'refresh-projects',
        label: '刷新项目列表',
        detail: '重新加载项目与会话',
        disabled: ui.navigationBusy,
        run: () => void actions.refreshProjects(),
      },
      {
        id: 'refresh-status',
        label: '刷新会话状态',
        detail: '重新连接当前会话',
        disabled: !ui.session || ui.navigationBusy,
        run: () => void actions.refreshStatus(),
      },
      {
        id: 'compact',
        label: '压缩会话历史',
        detail: '整理当前会话上下文',
        disabled: !canAct,
        run: () => void actions.sessionAction('compact'),
      },
      {
        id: 'left-sidebar',
        label: '显示 / 隐藏项目侧栏',
        detail: '调整工作区布局',
        keys: `${primaryKey} B`,
        run: () => toggleSide('left'),
      },
      {
        id: 'right-sidebar',
        label: '显示 / 隐藏工作区侧栏',
        detail: '文件、Git 与 Agent',
        disabled: !hasProject,
        keys: `${primaryKey} Alt B`,
        run: () => toggleSide('right'),
      },
      {
        id: 'terminal',
        label: '显示 / 隐藏终端',
        detail: '底部终端面板',
        keywords: 'terminal',
        disabled: !hasProject,
        keys: 'Ctrl `',
        run: toggleTerminal,
      },
      {
        id: 'new-terminal',
        label: '新建终端',
        detail: '新的终端标签页',
        keywords: 'terminal',
        disabled: !hasProject,
        keys: 'Ctrl Shift `',
        run: newTerminal,
      },
      ...ui.projects.flatMap((project) =>
        sessionsFor(project)
          .slice(0, 8)
          .map((row) => ({
            id: `session:${row.id}`,
            label: row.title || '新会话',
            detail: `切换会话 · ${projectName(project)}`,
            disabled: ui.navigationBusy || !!project.error,
            run: () => void actions.navigate(project, row.id),
          })),
      ),
    ];
  });
  const filtered = createMemo(() => {
    const terms = query().trim().toLocaleLowerCase().split(/\s+/);
    return commands().filter((command) =>
      terms.every((term) =>
        `${command.label} ${command.detail} ${command.keywords ?? ''}`.toLocaleLowerCase().includes(term),
      ),
    );
  });
  const commandsById = createMemo(() => new Map(filtered().map((command) => [command.id, command])));
  createEffect(() => {
    if (commandPaletteOpen()) {
      returnFocus = document.activeElement as HTMLElement;
      executing = false;
      setQuery('');
      setSelected(0);
    }
  });
  createEffect(() => {
    if (selected() >= filtered().length) setSelected(Math.max(0, filtered().length - 1));
  });
  function execute(command: Command) {
    if (command.disabled) return;
    executing = true;
    setCommandPaletteOpen(false);
    // Open the destination after the palette releases its focus trap.
    setTimeout(() => {
      restoreOverlayFocus(returnFocus);
      command.run();
    }, 0);
  }
  function keydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const count = filtered().length;
      if (count) {
        setSelected((selected() + (event.key === 'ArrowDown' ? 1 : -1) + count) % count);
        document.getElementById(`command-option-${selected()}`)?.scrollIntoView({ block: 'nearest' });
      }
    } else if (event.key === 'Enter') {
      event.preventDefault();
      const command = filtered()[selected()];
      if (command) execute(command);
    }
  }
  return (
    <Dialog
      open={commandPaletteOpen()}
      onOpenChange={setCommandPaletteOpen}
      translations={{ dismiss: '关闭' }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          id="command-palette"
          class="dialog-content command-palette"
          aria-modal="true"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            input.focus();
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            if (!executing) restoreOverlayFocus(returnFocus);
          }}
        >
          <Dialog.Title class="sr-only">命令面板</Dialog.Title>
          <Dialog.Description class="sr-only">
            搜索命令或会话，使用上下方向键选择，Enter 执行，Esc 关闭。
          </Dialog.Description>
          <div class="command-search">
            <Icon name="search" />
            <input
              ref={input}
              id="command-search"
              role="combobox"
              aria-label="搜索命令或会话"
              aria-autocomplete="list"
              aria-expanded="true"
              aria-controls="command-results"
              aria-activedescendant={filtered().length ? `command-option-${selected()}` : undefined}
              placeholder="搜索命令或会话…"
              autocomplete="off"
              value={query()}
              onInput={(event) => {
                setQuery(event.currentTarget.value);
                setSelected(0);
              }}
              onKeyDown={keydown}
            />
            <Dialog.CloseButton class="icon-button" aria-label="关闭命令面板">
              <Icon name="close" />
            </Dialog.CloseButton>
          </div>
          <div id="command-results" class="command-results" role="listbox" aria-label="命令">
            <For
              each={filtered().map((command) => command.id)}
              fallback={
                <p class="settings-empty" role="status">
                  没有匹配的命令或会话
                </p>
              }
            >
              {(id, index) => {
                const initial = commandsById().get(id)!;
                const command = () => commandsById().get(id) ?? initial;
                return (
                  <div
                    id={`command-option-${index()}`}
                    class="command-option"
                    role="option"
                    aria-selected={selected() === index()}
                    aria-disabled={command().disabled || undefined}
                    onPointerMove={() => setSelected(index())}
                    onClick={() => execute(command())}
                  >
                    <div>
                      <span>{command().label}</span>
                      <small>{command().detail}</small>
                    </div>
                    <Show when={command().keys}>
                      <kbd>{command().keys}</kbd>
                    </Show>
                  </div>
                );
              }}
            </For>
          </div>
          <div class="command-footer">
            <span>
              <kbd>↑</kbd>
              <kbd>↓</kbd> 选择
            </span>
            <span>
              <kbd>Enter</kbd> 执行
            </span>
            <span>
              <kbd>Esc</kbd> 关闭
            </span>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog>
  );
}
