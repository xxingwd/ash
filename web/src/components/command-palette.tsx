import { filterCommands } from '../command-search';
import { Tooltip, TooltipTrigger } from './tooltip';
import * as Dialog from '@kobalte/core/dialog';
import { Combobox, useComboboxContext } from '@kobalte/core/combobox';
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import {
  restoreOverlayFocus,
  commandPaletteOpen,
  setCommandPaletteOpen,
  openSettings,
  openProjectDialog,
} from '../overlays';
import {
  header,
  interactionLocked,
  openedProject,
  openedReady,
  openedSession,
  projects,
  projectName,
  sessionsFor,
  ui,
} from '../store';
import { actions } from '../actions';
import { toggleSide } from '../layout';
import { toggleTerminal, newTerminal } from '../terminal-state';
import { shortcutLabel } from '../shortcuts';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';
import { assignScroll } from '../reading';
import styles from './command-palette.module.css';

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
  const [revealRequest, setRevealRequest] = createSignal(0);
  let input!: HTMLInputElement;
  let returnFocus: HTMLElement | null = null;
  let executing: Command | null = null;
  const commands = createMemo<Command[]>(() => {
    header.version();
    projects.version();
    const project = openedProject();
    const hasProject = !!project;
    const session = openedSession();
    const canAct =
      !!session && openedReady() && !session.active_message_id && !session.queued && !interactionLocked();
    return [
      {
        id: 'new-session',
        label: '新建会话',
        detail: '在当前项目中开始新的会话',
        disabled: !hasProject,
        run: () => project && actions.openProject(project),
      },
      { id: 'open-project', label: '打开项目', detail: '添加项目目录', run: openProjectDialog },
      {
        id: 'settings',
        label: '全局设置',
        detail: '设置与偏好',
        keywords: 'settings',
        keys: shortcutLabel('settings'),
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
        id: 'bots',
        label: '管理 Bots',
        detail: 'Bot 配置、频道与投递',
        keywords: 'bots channels delivery',
        run: () => actions.showBots(),
      },
      {
        id: 'refresh',
        label: '刷新状态',
        detail: '重新连接并同步项目与会话',
        run: () => void actions.refresh(),
      },
      {
        id: 'compact',
        label: '压缩会话历史',
        detail: '整理当前会话上下文',
        disabled: !canAct,
        run: () => {
          const view = ui.opened;
          if (view) void actions.sessionAction('compact', { paneId: 'primary', view });
        },
      },
      {
        id: 'left-sidebar',
        label: '显示 / 隐藏项目侧栏',
        detail: '调整工作区布局',
        keys: shortcutLabel('toggleNavigation'),
        run: () => toggleSide('left'),
      },
      {
        id: 'right-sidebar',
        label: '显示 / 隐藏工作区侧栏',
        detail: '文件、Git 与 Agent',
        disabled: !hasProject,
        keys: shortcutLabel('toggleWorkspace'),
        run: () => toggleSide('right'),
      },
      {
        id: 'terminal',
        label: '显示 / 隐藏终端',
        detail: '底部终端面板',
        keywords: 'terminal',
        disabled: !hasProject,
        keys: shortcutLabel('toggleTerminal'),
        run: toggleTerminal,
      },
      {
        id: 'new-terminal',
        label: '新建终端',
        detail: '新的终端标签页',
        keywords: 'terminal',
        disabled: !hasProject,
        keys: shortcutLabel('newTerminal'),
        run: newTerminal,
      },
      ...ui.projects.flatMap((project) =>
        sessionsFor(project).map((row) => ({
          id: `session:${row.id}`,
          label: row.title || '新会话',
          detail: `切换会话 · ${projectName(project)}`,
          run: () => actions.navigate(project, row.id),
        })),
      ),
    ];
  });
  const filtered = createMemo(() => filterCommands(commands(), query()));
  const commandsById = createMemo(() => new Map(filtered().map((command) => [command.id, command])));
  const optionId = (id: string) => `command-option-${encodeURIComponent(id)}`;
  createEffect(() => {
    if (commandPaletteOpen()) {
      const active = document.activeElement;
      returnFocus = active instanceof HTMLElement && active !== document.body ? active : null;
      executing = null;
      setQuery('');
    }
  });
  function execute(command: Command) {
    if (command.disabled || executing) return;
    executing = command;
    setCommandPaletteOpen(false);
  }
  function Results() {
    const context = useComboboxContext();
    const manager = () => context.listState().selectionManager();
    const selected = () => manager().focusedKey();
    const selectedIndex = () => filtered().findIndex((command) => command.id === selected());
    // Keep a still-valid business identity through title, status and ordering updates.
    createEffect(() => {
      const command = commandsById().get(selected() ?? '');
      if (!command || command.disabled)
        manager().setFocusedKey(filtered().find((command) => !command.disabled)?.id);
    });
    let results!: HTMLDivElement;
    // Keyboard/search follows the selection; direct list interaction releases it.
    let following = true;
    let scrollTop = 0;
    let frame = 0;
    const pause = () => {
      following = false;
    };
    const scroll = () => {
      // Shrinking content may clamp scrollTop without a user scroll.
      const clamped = Math.max(0, Math.min(scrollTop, results.scrollHeight - results.clientHeight));
      if (results.scrollTop !== clamped) pause();
      scrollTop = results.scrollTop;
    };
    const schedule = () => {
      if (!following || frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        scroll();
        if (!following) return;
        const id = selected();
        const option = id && document.getElementById(optionId(id));
        if (!option) return;
        const box = option.getBoundingClientRect();
        const top = results.getBoundingClientRect().top + results.clientTop;
        const bottom = top + results.clientHeight;
        // Oversized options align at the top rather than alternating between both edges.
        const shift =
          box.top < top || box.height > results.clientHeight
            ? box.top - top
            : Math.max(0, box.bottom - bottom);
        assignScroll(results, results.scrollTop + shift);
        scrollTop = results.scrollTop;
      });
    };
    const resize = new ResizeObserver(schedule);
    onMount(() => resize.observe(results));
    onCleanup(() => {
      resize.disconnect();
      cancelAnimationFrame(frame);
    });
    createEffect(() => {
      selected();
      selectedIndex();
      schedule();
    });
    createEffect(
      on(revealRequest, () => {
        following = true;
        scrollTop = results.scrollTop;
        schedule();
      }),
    );
    return (
      <Combobox.Listbox<string, never, typeof ScrollArea>
        as={ScrollArea}
        ref={results}
        id="command-results"
        class="command-results"
        onScroll={scroll}
        onWheel={pause}
        onPointerDown={pause}
        onScrollDragChange={(dragging) => {
          if (dragging) pause();
        }}
        // All options remain mounted. The custom collection renderer preserves business
        // identities and owns scrolling instead of Kobalte's scrollIntoView behavior.
        scrollToItem={schedule}
      >
        {(collection) => (
          <For
            each={filtered().map((command) => command.id)}
            fallback={
              <p class="settings-empty" role="status">
                没有匹配的命令或会话
              </p>
            }
          >
            {(id) => {
              let option!: HTMLDivElement;
              const initial = collection().getItem(id)!;
              const initialCommand = commandsById().get(id)!;
              const item = () => collection().getItem(id) ?? initial;
              const command = () => commandsById().get(id) ?? initialCommand;
              onMount(() => resize.observe(option));
              onCleanup(() => resize.unobserve(option));
              return (
                <Combobox.Item
                  as="div"
                  ref={option}
                  item={item()}
                  id={optionId(id)}
                  class="command-option"
                  onPointerMove={(event) => {
                    if (event.pointerType === 'mouse' && !event.buttons) pause();
                  }}
                >
                  <div>
                    <Combobox.ItemLabel as="span">{command().label}</Combobox.ItemLabel>
                    <Combobox.ItemDescription as="small">{command().detail}</Combobox.ItemDescription>
                  </div>
                  <Show when={command().keys}>
                    <kbd>{command().keys}</kbd>
                  </Show>
                </Combobox.Item>
              );
            }}
          </For>
        )}
      </Combobox.Listbox>
    );
  }
  function Search() {
    onMount(() => {
      const guard = (event: KeyboardEvent) => {
        // Kobalte 0.13 handles Enter even when default is prevented.
        if (event.isComposing || event.keyCode === 229) event.stopImmediatePropagation();
      };
      input.addEventListener('keydown', guard, true);
      onCleanup(() => input.removeEventListener('keydown', guard, true));
    });
    return (
      <Combobox.Control class="command-search">
        <Icon name="search" />
        <Combobox.Input
          class="text-input"
          ref={input}
          id="command-search"
          aria-label="搜索命令或会话"
          onKeyDown={(event) => {
            if (['ArrowDown', 'ArrowUp', 'Home', 'End', 'PageDown', 'PageUp'].includes(event.key))
              setRevealRequest((request) => request + 1);
          }}
        />
        <Tooltip content="关闭命令面板">
          <TooltipTrigger as={Dialog.CloseButton} class="icon-button" aria-label="关闭命令面板">
            <Icon name="close" />
          </TooltipTrigger>
        </Tooltip>
      </Combobox.Control>
    );
  }
  return (
    <Dialog.Root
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
            const command = executing;
            executing = null;
            restoreOverlayFocus(returnFocus);
            if (command) {
              // Kobalte releases its focus scope after this callback. Run the command
              // at that lifecycle boundary, not in a timer racing the focus trap.
              queueMicrotask(() => {
                command.run();
                restoreOverlayFocus(returnFocus);
              });
            }
          }}
        >
          <Dialog.Title class="sr-only">命令面板</Dialog.Title>
          <Dialog.Description class="sr-only">
            搜索命令或会话，使用上下方向键选择，Enter 执行，Esc 关闭。
          </Dialog.Description>
          <Combobox<string>
            class={styles.root}
            open
            virtualized
            shouldFocusWrap
            allowsEmptyCollection
            closeOnSelection={false}
            noResetInputOnBlur
            value={null}
            options={filtered().map((command) => command.id)}
            optionLabel={(id) => commandsById().get(id)?.label ?? id}
            optionTextValue={(id) => commandsById().get(id)?.label ?? id}
            optionDisabled={(id) => !!commandsById().get(id)?.disabled}
            defaultFilter={() => true}
            placeholder="搜索命令或会话…"
            translations={{
              triggerLabel: '显示命令',
              listboxLabel: '命令',
              focusAnnouncement: (label) => label,
              countAnnouncement: () => undefined,
              selectedAnnouncement: (label) => `执行 ${label}`,
            }}
            onInputChange={(value) => {
              setQuery(value);
              setRevealRequest((request) => request + 1);
            }}
            onChange={(id) => {
              const command = id && commandsById().get(id);
              if (command) execute(command);
            }}
          >
            <Search />
            <Results />
          </Combobox>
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
    </Dialog.Root>
  );
}
