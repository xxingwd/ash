import { ScrollArea } from './scroll-area';
import { Dialog } from '@kobalte/core/dialog';
import { Tabs } from '@kobalte/core/tabs';
import { Combobox } from '@kobalte/core/combobox';
import { Button } from '@kobalte/core/button';
import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import {
  restoreOverlayFocus,
  settingsOpen,
  setSettingsOpen,
  settingsTab,
  setSettingsTab,
  type SettingsTab,
} from '../overlays';
import { ShortcutsList } from './dialogs';
import { ModelsSettings } from './settings-models';
import { ExtensionsSettings } from './settings-extensions';
import { Icon } from './icon';
import { fontGroups, fonts, selectFonts } from '../fonts';

const sections = [
  { id: 'appearance', label: '外观', icon: 'appearance', description: '' },
  { id: 'shortcuts', label: '快捷键', icon: 'keyboard', description: '通过键盘快速访问常用操作。' },
  { id: 'models', label: '模型管理', icon: 'models', description: '管理供应商连接和可用模型。' },
  { id: 'extensions', label: '扩展', icon: 'extensions', description: '连接 MCP 服务，管理 Agent 技能。' },
] as const;

export function SettingsDialog() {
  let returnFocus: HTMLElement | null = null;
  createEffect(() => {
    if (settingsOpen()) returnFocus = document.activeElement as HTMLElement;
  });
  return (
    <Dialog open={settingsOpen()} onOpenChange={setSettingsOpen} translations={{ dismiss: '关闭' }}>
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content
          id="settings-dialog"
          class="dialog-content settings-dialog"
          aria-modal="true"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            restoreOverlayFocus(returnFocus);
          }}
        >
          <header class="settings-heading">
            <Dialog.Title>全局设置</Dialog.Title>
            <Dialog.Description class="sr-only">外观、快捷键、模型管理与扩展设置</Dialog.Description>
            <Dialog.CloseButton id="close-settings" class="icon-button" aria-label="关闭全局设置">
              <Icon name="close" />
            </Dialog.CloseButton>
          </header>
          <Tabs
            class="settings-layout"
            orientation="vertical"
            value={settingsTab()}
            onChange={(value) => setSettingsTab(value as SettingsTab)}
          >
            <Tabs.List class="settings-nav" aria-label="设置分类">
              <For each={sections}>
                {(section) => (
                  <Tabs.Trigger value={section.id}>
                    <Icon name={section.icon} />
                    {section.label}
                  </Tabs.Trigger>
                )}
              </For>
            </Tabs.List>
            <ScrollArea class="settings-panels" tabIndex={0} aria-label="设置内容">
              <For each={sections}>
                {(section) => (
                  <Tabs.Content
                    value={section.id}
                    class="settings-panel"
                    hidden={settingsTab() !== section.id}
                    forceMount
                  >
                    <h3>{section.label}</h3>
                    <Show when={section.description}>
                      <p class="settings-description">{section.description}</p>
                    </Show>
                    <Show when={section.id === 'appearance'}>
                      <AppearanceSettings />
                    </Show>
                    <Show when={section.id === 'shortcuts'}>
                      <ShortcutsList />
                    </Show>
                    <Show when={section.id === 'models'}>
                      <ModelsSettings />
                    </Show>
                    <Show when={section.id === 'extensions'}>
                      <ExtensionsSettings />
                    </Show>
                  </Tabs.Content>
                )}
              </For>
            </ScrollArea>
          </Tabs>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog>
  );
}

function AppearanceSettings() {
  const [theme, setTheme] = createSignal(document.documentElement.dataset.themePreference ?? 'system');
  const update = () => setTheme(document.documentElement.dataset.themePreference ?? 'system');
  window.addEventListener('ash-theme-change', update);
  onCleanup(() => window.removeEventListener('ash-theme-change', update));
  return (
    <div class="appearance-settings">
      <label class="appearance-field">
        <span>配色</span>
        <select
          aria-label="配色"
          value={theme()}
          onChange={(event) =>
            window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: event.currentTarget.value }))
          }
        >
          <option value="system">系统</option>
          <option value="dark">深色</option>
          <option value="light">浅色</option>
        </select>
      </label>
      <For each={fontGroups}>{(group) => <FontSelect group={group} />}</For>
    </div>
  );
}

type FontChoice = (typeof fontGroups)[number]['choices'][number];

function FontSelect(props: { group: (typeof fontGroups)[number] }) {
  let field!: HTMLDivElement;
  const [portalMount, setPortalMount] = createSignal<HTMLElement>();
  onMount(() => setPortalMount(field.closest<HTMLElement>('#settings-dialog') ?? undefined));
  const options: FontChoice[] = [...props.group.choices];
  const selected = () =>
    fonts()[props.group.id].flatMap((id) => options.filter((choice) => choice.id === id));
  const [query, setQuery] = createSignal('');
  return (
    <Combobox<FontChoice>
      ref={field}
      class="appearance-field"
      multiple
      options={options}
      value={selected()}
      onChange={(choices) =>
        selectFonts(
          props.group.id,
          choices.map((choice) => choice.id),
        )
      }
      onInputChange={setQuery}
      optionValue="id"
      optionTextValue="label"
      optionLabel="label"
      defaultFilter="contains"
      selectionBehavior="toggle"
      closeOnSelection={false}
      allowsEmptyCollection
      triggerMode="focus"
      gutter={4}
      itemComponent={(props) => (
        <Combobox.Item item={props.item} class="font-option" onMouseDown={(event) => event.preventDefault()}>
          <Combobox.ItemLabel>{props.item.rawValue.label}</Combobox.ItemLabel>
          <Combobox.ItemIndicator>
            <Icon name="check" />
          </Combobox.ItemIndicator>
        </Combobox.Item>
      )}
    >
      <Combobox.Label class="appearance-label">{props.group.label}</Combobox.Label>
      <Combobox.Control<FontChoice> class="font-control">
        {(state) => (
          <>
            <div class="font-values">
              <For each={state.selectedOptions()}>
                {(choice) => (
                  <Button
                    class="font-value"
                    aria-label={`移除 ${choice.label}`}
                    onClick={() => state.remove(choice)}
                  >
                    {choice.label}
                    <Icon name="close" />
                  </Button>
                )}
              </For>
              <Combobox.Input class="font-search" />
            </div>
            <Combobox.Trigger class="font-trigger" aria-label="展开">
              <Icon name="chevron" />
            </Combobox.Trigger>
          </>
        )}
      </Combobox.Control>
      <Combobox.Portal mount={portalMount()}>
        <Combobox.Content class="font-menu" onCloseAutoFocus={(event) => event.preventDefault()}>
          <Combobox.Listbox />
          <Show
            when={
              !options.some((choice) =>
                choice.label.toLocaleLowerCase().includes(query().toLocaleLowerCase()),
              )
            }
          >
            <p class="font-empty">无匹配字体</p>
          </Show>
        </Combobox.Content>
      </Combobox.Portal>
    </Combobox>
  );
}
