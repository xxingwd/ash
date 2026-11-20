import { Tabs } from '@kobalte/core/tabs';
import { Button } from '@kobalte/core/button';
import { IconButton } from './icon-button';
import { createEffect, onCleanup, onMount, For } from 'solid-js';
import { TerminalPanel } from './terminal-panel';
import { PanelTab } from './panel-tab';
import { Icon } from './icon';
import { shortcutLabel } from '../shortcuts';
import {
  terminalTabs,
  activeTerminal,
  selectTerminal,
  terminalOpen,
  terminalHeight,
  resizeTerminal,
  saveTerminalHeight,
  newTerminal,
  closeTerminal,
  hideTerminal,
  terminalFocus,
  terminalExited,
  terminalCreating,
} from '../terminal-state';

export function TerminalDock() {
  let dock!: HTMLElement;
  let drag: { y: number; height: number; pointer: number } | undefined;
  const available = () => dock?.parentElement?.clientHeight ?? innerHeight;
  function constrain() {
    resizeTerminal(terminalHeight(), available());
  }
  function finish() {
    drag = undefined;
    document.documentElement.classList.remove('resizing-terminal');
    saveTerminalHeight();
  }
  onMount(() => {
    constrain();
    window.addEventListener('resize', constrain);
  });
  onCleanup(() => {
    finish();
    window.removeEventListener('resize', constrain);
  });
  createEffect(() => {
    if (terminalOpen()) constrain();
  });
  return (
    <section
      ref={dock}
      class="terminal-dock"
      data-shortcut-scope="terminal"
      hidden={!terminalOpen()}
      style={{ height: `${terminalHeight()}px` }}
      aria-label="底部终端面板"
    >
      <Button
        as="div"
        class="terminal-resizer"
        role="separator"
        tabIndex={0}
        aria-label="调整终端高度"
        aria-orientation="horizontal"
        aria-valuemin={120}
        aria-valuemax={Math.max(120, available() - 240)}
        aria-valuenow={terminalHeight()}
        onDblClick={() => {
          resizeTerminal(280, available());
          saveTerminalHeight();
        }}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          drag = { y: event.clientY, height: terminalHeight(), pointer: event.pointerId };
          event.currentTarget.setPointerCapture(event.pointerId);
          document.documentElement.classList.add('resizing-terminal');
          event.preventDefault();
        }}
        onPointerMove={(event) => {
          if (drag?.pointer === event.pointerId)
            resizeTerminal(drag.height + drag.y - event.clientY, available());
        }}
        onPointerUp={finish}
        onPointerCancel={finish}
        onLostPointerCapture={finish}
        onKeyDown={(event) => {
          if (event.key === 'Home') resizeTerminal(280, available());
          else if (event.key === 'ArrowUp' || event.key === 'ArrowDown')
            resizeTerminal(
              terminalHeight() + (event.key === 'ArrowUp' ? 1 : -1) * (event.shiftKey ? 40 : 10),
              available(),
            );
          else return;
          event.preventDefault();
          saveTerminalHeight();
        }}
      />
      <Tabs class="terminal-dock-tabs" value={activeTerminal()} onChange={selectTerminal}>
        <div class="terminal-dock-heading">
          <Tabs.List class="workspace-tab-list" aria-label="终端标签页">
            <For each={terminalTabs()}>
              {(tab) => (
                <PanelTab
                  value={tab.id}
                  title={tab.title}
                  selected={activeTerminal() === tab.id}
                  closeLabel={`结束 ${tab.title}`}
                  close={() => void closeTerminal(tab.id)}
                />
              )}
            </For>
          </Tabs.List>
          <IconButton
            class="icon-button"
            aria-label="新建终端"
            disabled={terminalCreating()}
            aria-busy={terminalCreating()}
            tooltip={`新建终端（${shortcutLabel('newTerminal')}）`}
            onClick={newTerminal}
          >
            <Icon name="plus" />
          </IconButton>
          <IconButton
            class="icon-button"
            aria-label="隐藏终端面板"
            tooltip={`隐藏终端面板（${shortcutLabel('toggleTerminal')}）`}
            onClick={hideTerminal}
          >
            <Icon name="hideTerminal" />
          </IconButton>
        </div>
        <For each={terminalTabs()}>
          {(tab) => (
            <Tabs.Content
              class="terminal-dock-content"
              value={tab.id}
              forceMount
              hidden={activeTerminal() !== tab.id}
            >
              <TerminalPanel
                projectId={tab.project_id}
                terminalId={tab.id}
                visible={terminalOpen() && activeTerminal() === tab.id}
                onDetached={terminalExited}
                focusRequest={terminalOpen() && activeTerminal() === tab.id ? terminalFocus() : 0}
              />
            </Tabs.Content>
          )}
        </For>
      </Tabs>
    </section>
  );
}
