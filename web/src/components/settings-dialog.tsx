import { Tooltip, TooltipTrigger } from './tooltip';
import { ScrollArea } from './scroll-area';
import * as Dialog from '@kobalte/core/dialog';
import { Tabs } from '@kobalte/core/tabs';
import { Combobox } from '@kobalte/core/combobox';
import { Button } from '@kobalte/core/button';
import { NumberField } from '@kobalte/core/number-field';
import { Slider } from '@kobalte/core/slider';
import { batch, createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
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
import { ProfilesSettings } from './settings-profiles';
import { ExtensionsSettings } from './settings-extensions';
import { ArchivedSessionsSettings } from './settings-sessions';
import { NotificationsSettings } from './settings-notifications';
import { Icon } from './icon';
import { AshLogo } from './brand';
import { SelectField } from './select-field';
import { fontGroups, fonts, selectFonts, selectTextScale, textScalePercent, textScaleRange } from '../fonts';
import { createMediaQuery } from '../media';
import { assignScroll } from '../reading';
import type { Models, Project } from '../protocol';
import type { RpcClient } from '../rpc-client';
import sliderStyles from './settings-dialog.module.css';

const sections = [
  { id: 'appearance', label: '外观', icon: 'appearance' },
  { id: 'notifications', label: '通知', icon: 'bell' },
  { id: 'shortcuts', label: '快捷键', icon: 'keyboard' },
  {
    id: 'models',
    label: '模型管理',
    icon: 'models',
    description: '按供应商管理连接与模型，修改后保存生效。',
  },
  {
    id: 'profiles',
    label: 'Profile',
    icon: 'file',
    description: '查看内置 Profile 的指令和资源设置。内置 Profile 不可编辑。',
  },
  {
    id: 'extensions',
    label: '扩展',
    icon: 'extensions',
    description: '管理普通会话使用的 MCP 服务与技能，配置修改后保存。',
  },
  {
    id: 'archived',
    label: '归档会话',
    icon: 'archive',
    description: '取消归档可将会话放回项目列表；永久删除后无法恢复。',
  },
] as const;

export function SettingsDialog(props: {
  rpc: RpcClient;
  projects: readonly Project[];
  archiveVersion: number | undefined;
  directory: string | undefined;
  refreshModels: () => Promise<Models>;
}) {
  const mobile = createMediaQuery('(max-width: 700px)');
  const [footer, setFooter] = createSignal<HTMLElement>();
  let panels: HTMLDivElement | undefined;
  let returnFocus: HTMLElement | null = null;
  createEffect(() => {
    settingsTab();
    if (panels) assignScroll(panels, 0);
  });
  createEffect(() => {
    if (settingsOpen()) returnFocus = document.activeElement as HTMLElement;
  });
  return (
    <Dialog.Root open={settingsOpen()} onOpenChange={setSettingsOpen} translations={{ dismiss: '关闭' }}>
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
            <div class="brand">
              <AshLogo />
              <Dialog.Title>全局设置</Dialog.Title>
            </div>
            <Dialog.Description class="sr-only">
              外观、通知、快捷键、模型管理、Profile、扩展与归档会话设置
            </Dialog.Description>
            <Tooltip
              portalMount={() => document.getElementById('settings-dialog') ?? undefined}
              content="关闭全局设置"
            >
              <TooltipTrigger
                as={Dialog.CloseButton}
                id="close-settings"
                class="icon-button"
                aria-label="关闭全局设置"
              >
                <Icon name="close" />
              </TooltipTrigger>
            </Tooltip>
          </header>
          <Tabs
            class="settings-layout"
            orientation={mobile() ? 'horizontal' : 'vertical'}
            value={settingsTab()}
            onChange={(value) => setSettingsTab(value as SettingsTab)}
          >
            <ScrollArea class="settings-nav-scroll">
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
            </ScrollArea>
            <div class="settings-body">
              <ScrollArea ref={panels} class="settings-panels" tabIndex={0} aria-label="设置内容">
                <For each={sections}>
                  {(section) => (
                    <Tabs.Content
                      value={section.id}
                      class="settings-panel"
                      hidden={settingsTab() !== section.id}
                      forceMount
                    >
                      <h3>{section.label}</h3>
                      {'description' in section && <p class="settings-description">{section.description}</p>}
                      <Show when={section.id === 'appearance'}>
                        <AppearanceSettings />
                      </Show>
                      <Show when={section.id === 'notifications'}>
                        <NotificationsSettings />
                      </Show>
                      <Show when={section.id === 'shortcuts'}>
                        <ShortcutsList />
                      </Show>
                      <Show when={section.id === 'models'}>
                        <Show when={props.rpc.hostResources()} fallback={<UnavailableSettings />}>
                          <ModelsSettings rpc={props.rpc} refreshModels={props.refreshModels} />
                        </Show>
                      </Show>
                      <Show when={section.id === 'profiles'}>
                        <ProfilesSettings active={settingsTab() === 'profiles'} />
                      </Show>
                      <Show when={section.id === 'archived'}>
                        <ArchivedSessionsSettings
                          rpc={props.rpc}
                          projects={props.projects}
                          version={props.archiveVersion}
                          active={settingsTab() === 'archived'}
                        />
                      </Show>
                      <Show when={section.id === 'extensions'}>
                        <Show when={props.rpc.hostResources()} fallback={<UnavailableSettings />}>
                          <ExtensionsSettings footerMount={footer()} directory={props.directory} />
                        </Show>
                      </Show>
                    </Tabs.Content>
                  )}
                </For>
              </ScrollArea>
              <div class="settings-footer" hidden={settingsTab() !== 'extensions'} ref={setFooter} />
            </div>
          </Tabs>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function UnavailableSettings() {
  return <p class="settings-empty">此预览不提供服务器配置。请通过已认证的设置入口管理。</p>;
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
        <SelectField
          label="配色"
          value={theme()}
          onChange={(value) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: value }))}
          options={[
            { value: 'system', label: '系统' },
            { value: 'dark', label: '深色' },
            { value: 'light', label: '浅色' },
          ]}
        />
      </label>
      <TextScaleSettings />
      <For each={fontGroups}>{(group) => <FontSelect group={group} />}</For>
      <div class="appearance-preview">
        <strong>字体预览</strong>
        <p>这是工作区的文字预览。A quiet space for your next idea.</p>
        <code>const idea = await ash.run();</code>
      </div>
    </div>
  );
}

function TextScaleSettings() {
  const [pending, setPending] = createSignal<number>();
  const [draft, setDraft] = createSignal<string>();
  const value = () => pending() ?? textScalePercent();
  const { min, max } = textScaleRange;
  let timer: number | undefined;
  const commit = (percent: number) => {
    window.clearTimeout(timer);
    batch(() => {
      selectTextScale(percent);
      setPending(undefined);
    });
  };
  const commitInput = () => {
    const input = draft()?.trim();
    commit(input ? Number(input) : value());
    setDraft(undefined);
  };
  const schedule = (percent: number) => {
    setPending(percent);
    window.clearTimeout(timer);
    // The control follows the pointer without reflowing the whole workspace on every move.
    timer = window.setTimeout(() => commit(value()), 120);
  };
  onCleanup(() => {
    if (pending() !== undefined || draft() !== undefined) commitInput();
  });
  return (
    <Slider
      class="appearance-field"
      value={[value()]}
      minValue={min}
      maxValue={max}
      step={1}
      onChange={([percent]) => schedule(percent)}
      onChangeEnd={() => commit(value())}
    >
      <Slider.Label as="span">界面缩放</Slider.Label>
      <div class={sliderStyles.control}>
        <Slider.Track class={sliderStyles.track}>
          <Slider.Fill class={sliderStyles.fill} />
          <Slider.Thumb class={sliderStyles.thumb} aria-valuetext={`${value()}%`} />
        </Slider.Track>
        <div class={sliderStyles.value}>
          <NumberField
            class="form-field"
            value={draft() ?? String(value())}
            minValue={min}
            maxValue={max}
            step={1}
            format={false}
            changeOnWheel={false}
            onChange={setDraft}
          >
            <NumberField.Input
              aria-label="界面缩放百分比"
              inputMode="numeric"
              onBlur={commitInput}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.isComposing) commitInput();
              }}
            />
          </NumberField>
          <span aria-hidden="true">%</span>
        </div>
        <Button class="text-button" aria-label="重置界面缩放" onClick={() => commit(100)}>
          重置
        </Button>
      </div>
    </Slider>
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
      triggerMode="input"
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
              <Combobox.Input class="text-input font-search" />
            </div>
            <Tooltip
              portalMount={() => document.getElementById('settings-dialog') ?? undefined}
              content="展开字体列表"
            >
              <TooltipTrigger as={Combobox.Trigger} class="font-trigger" aria-label="展开">
                <Icon name="chevron" />
              </TooltipTrigger>
            </Tooltip>
          </>
        )}
      </Combobox.Control>
      <Combobox.Portal mount={portalMount()}>
        <Combobox.Content
          class="font-menu"
          onCloseAutoFocus={(event) => {
            event.preventDefault();
            // Closing the final nested focus scope can leave Tab on the document body.
            if (settingsOpen() && document.activeElement === document.body)
              field.closest('#settings-dialog')?.querySelector<HTMLButtonElement>('#close-settings')?.focus();
          }}
        >
          <Combobox.Listbox as={ScrollArea} class="font-options" />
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
