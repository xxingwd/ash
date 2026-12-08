import { createDelayedLoading } from '../delayed-loading';
import { IconButton } from './icon-button';
import { SwitchField } from './switch-field';
import { FormField } from './form-field';
import { SettingsAdvanced } from './settings-advanced';
import { SettingsDisclosureRow } from './settings-disclosure';
import { TextField } from '@kobalte/core/text-field';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { Tabs } from '@kobalte/core/tabs';
import { createMemo, createSignal, For, onMount, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';
import { v4 as newId } from 'uuid';
import { api } from '../api';
import { header, openedProject } from '../store';
import {
  useSettingsRequest,
  jsonArgs,
  jsonObject,
  importMcpServers,
  type ExtensionConfiguration,
  type McpServer,
  type Skill,
} from '../settings-api';
import { SettingsFeedback } from './settings-models';
import { Icon, Spinner } from './icon';
import { SelectField } from './select-field';
import styles from './settings-extensions.module.css';

type EditableServer = McpServer & { key: string; argsText?: string; envText?: string };
export function ExtensionsSettings(props: { footerMount: HTMLElement | undefined }) {
  const request = useSettingsRequest();
  const [loaded, setLoaded] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [refreshing, setRefreshing] = createSignal(false);
  const [installing, setInstalling] = createSignal(false);
  const loading = createDelayedLoading(() => request.busy() && !loaded());
  const refreshLoading = createDelayedLoading(refreshing);
  const [tab, setTab] = createSignal('skills');
  const [servers, setServers] = createSignal<EditableServer[]>([]);
  const [savedServers, setSavedServers] = createSignal('');
  const [savedDisabled, setSavedDisabled] = createSignal('');
  const [disabled, setDisabled] = createSignal<string[]>([]);
  const [skills, setSkills] = createSignal<Skill[]>([]);
  const [importText, setImportText] = createSignal('');
  const [installOpen, setInstallOpen] = createSignal(false);
  const [gitUrl, setGitUrl] = createSignal('');
  const [scope, setScope] = createSignal('project');
  const directory = createMemo(() => {
    header.version();
    return openedProject()?.directory;
  });
  const keys = createMemo(() => servers().map((s) => s.key));
  const skillNames = createMemo(() => skills().map((skill) => skill.name));
  const serverDraft = createMemo(() =>
    JSON.stringify(
      servers().map((s) => ({
        name: s.name,
        command: s.command,
        enabled: s.enabled,
        args: s.argsText ?? JSON.stringify(s.args, null, 2),
        env: s.envText ?? JSON.stringify(s.env ?? {}, null, 2),
      })),
    ),
  );
  const disabledDraft = createMemo(() => JSON.stringify([...disabled()].sort()));
  const serversDirty = () => loaded() && serverDraft() !== savedServers();
  const dirty = () => loaded() && (serversDirty() || disabledDraft() !== savedDisabled());
  function markSaved() {
    setSavedServers(serverDraft());
    setSavedDisabled(disabledDraft());
  }
  function loadServers(values: McpServer[]) {
    setServers((current) =>
      values.map((server) => ({
        ...server,
        key: current.find((item) => item.name === server.name)?.key ?? newId(),
      })),
    );
    setSavedServers(serverDraft());
  }
  const skillUrl = () =>
    `/api/settings/skills${directory() ? `?directory=${encodeURIComponent(directory()!)}` : ''}`;
  async function load() {
    const result = await request.run(async (signal) => {
      const [config, skills] = await Promise.all([
        api<ExtensionConfiguration>('/api/settings/extensions', { signal }),
        api<Skill[]>(skillUrl(), { signal }),
      ]);
      return { config, skills };
    });
    if (result) {
      loadServers(result.config.mcp_servers);
      setDisabled(result.config.disabled_skills);
      setSkills(result.skills);
      markSaved();
      setLoaded(true);
    }
  }
  onMount(() => void load());
  async function refresh() {
    setRefreshing(true);
    if (tab() === 'skills') {
      const result = await request.run((signal) => api<Skill[]>(skillUrl(), { signal }));
      if (result) setSkills(result);
    } else {
      const result = await request.run((signal) =>
        api<ExtensionConfiguration>('/api/settings/extensions', { signal }),
      );
      if (result) loadServers(result.mcp_servers);
    }
    setRefreshing(false);
  }
  function update(key: string, change: Partial<EditableServer>) {
    setServers((values) => values.map((s) => (s.key === key ? { ...s, ...change } : s)));
  }
  function importServers() {
    try {
      const incoming = importMcpServers(importText(), servers()).map((server) => ({
        ...server,
        key: newId(),
      }));
      setServers((values) => [...values, ...incoming]);
      setImportText('');
      request.setError('');
      request.setMessage('已导入，请保存扩展配置。');
    } catch (error) {
      request.setError(error instanceof Error ? error.message : 'MCP 配置格式错误。');
    }
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    setSaving(true);
    const result = await request.run(async (signal) => {
      const config: ExtensionConfiguration = {
        mcp_servers: servers().map((s) => ({
          name: s.name.trim(),
          command: s.command.trim(),
          enabled: s.enabled,
          args: s.argsText === undefined ? s.args : jsonArgs(s.argsText),
          env: s.envText === undefined ? s.env : jsonObject(s.envText),
        })),
        disabled_skills: disabled(),
      };
      await api('/api/settings/extensions', { method: 'PUT', signal, body: config });
      return true;
    });
    setSaving(false);
    if (result) {
      markSaved();
      request.setMessage('扩展配置已保存，后续执行立即使用新配置。');
    }
  }
  async function installSkills() {
    setInstalling(true);
    const result = await request.run(async (signal) => {
      const installed = await api<{ names: string[]; directory: string }>('/api/settings/skills', {
        method: 'POST',
        signal,
        body: { url: gitUrl().trim(), directory: scope() === 'project' ? (directory() ?? null) : null },
      });
      const skills = await api<Skill[]>(skillUrl(), { signal });
      return { installed, skills };
    });
    setInstalling(false);
    if (result) {
      setSkills(result.skills);
      setInstallOpen(false);
      setGitUrl('');
      request.setMessage(`已安装 ${result.installed.names.join('、')}，后续执行立即可用。`);
    }
  }
  return (
    <div class="extensions-settings">
      <Show
        when={loaded()}
        fallback={
          <div class="settings-loading" aria-busy={request.busy()}>
            <Show when={loading()}>
              <Spinner />
              正在加载扩展…
            </Show>
            <Show when={!request.busy() && request.error()}>
              <Button class="secondary-button" onClick={load}>
                重新加载
              </Button>
            </Show>
            <SettingsFeedback {...request} />
          </div>
        }
      >
        <form id="extensions-form" onSubmit={save} aria-busy={request.busy()}>
          <fieldset disabled={request.busy()}>
            <Tabs value={tab()} onChange={setTab} class={styles.tabs}>
              <div class={styles.toolbar}>
                <Tabs.List class={styles.tabList} aria-label="扩展分类">
                  <Tabs.Trigger class={styles.tab} value="skills">
                    Skills <span class={styles.count}>{skills().length}</span>
                  </Tabs.Trigger>
                  <Tabs.Trigger class={styles.tab} value="mcp">
                    MCP <span class={styles.count}>{servers().length}</span>
                  </Tabs.Trigger>
                </Tabs.List>
                <div class={styles.actions}>
                  <IconButton
                    portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                    class="icon-button"
                    type="button"
                    aria-label={tab() === 'skills' ? '刷新技能' : '刷新 MCP'}
                    tooltip={tab() === 'skills' ? '重新扫描技能' : '重新读取 MCP 配置'}
                    aria-description={
                      tab() === 'mcp' && serversDirty() ? '请先保存 MCP 配置再刷新。' : undefined
                    }
                    disabled={request.busy() || (tab() === 'mcp' && serversDirty())}
                    onClick={refresh}
                  >
                    <Show when={refreshLoading()} fallback={<Icon name="refresh" />}>
                      <Spinner />
                    </Show>
                  </IconButton>
                  <IconButton
                    portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                    class="icon-button"
                    type="button"
                    aria-label={tab() === 'skills' ? '添加技能' : '添加 MCP'}
                    tooltip={tab() === 'skills' ? '从 Git 安装技能' : '添加 MCP 服务'}
                    disabled={request.busy() || (tab() === 'skills' && installOpen())}
                    onClick={() => {
                      if (tab() === 'mcp')
                        setServers((values) => [
                          ...values,
                          { key: newId(), name: '', command: '', args: [], env: null, enabled: true },
                        ]);
                      else setInstallOpen(true);
                    }}
                  >
                    <Icon name="plus" />
                  </IconButton>
                </div>
              </div>
              <Tabs.Content value="mcp" forceMount hidden={tab() !== 'mcp'}>
                <div class="settings-list">
                  <For each={keys()} fallback={<p class="settings-empty">尚未配置 MCP 服务。</p>}>
                    {(key) => (
                      <ServerEditor
                        server={servers().find((s) => s.key === key)!}
                        disabled={request.busy()}
                        onChange={(change) => update(key, change)}
                        onRemove={() => setServers((values) => values.filter((s) => s.key !== key))}
                      />
                    )}
                  </For>
                </div>
                <SettingsAdvanced label="导入 MCP 配置">
                  <FormField
                    label="配置 JSON"
                    accessibleLabel="导入 MCP 配置 JSON"
                    value={importText()}
                    disabled={request.busy()}
                    onChange={setImportText}
                  >
                    <TextField.TextArea
                      rows="4"
                      spellcheck={false}
                      placeholder={
                        '{"mcpServers":{"filesystem":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem","/path"]}}}'
                      }
                    />
                  </FormField>
                  <Button
                    class="secondary-button"
                    type="button"
                    disabled={!importText().trim()}
                    onClick={importServers}
                  >
                    导入配置
                  </Button>
                </SettingsAdvanced>
              </Tabs.Content>
              <Tabs.Content value="skills" forceMount hidden={tab() !== 'skills'}>
                <div class="settings-list">
                  <Show when={installOpen()}>
                    <div class="skill-install">
                      <div class="settings-card-heading">
                        <strong>从 Git 安装技能</strong>
                        <IconButton
                          portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                          class="icon-button"
                          type="button"
                          aria-label="取消添加技能"
                          tooltip="取消添加技能"
                          onClick={() => setInstallOpen(false)}
                        >
                          <Icon name="close" />
                        </IconButton>
                      </div>
                      <FormField
                        label="Git 仓库地址"
                        accessibleLabel="技能 Git 地址"
                        value={gitUrl()}
                        disabled={request.busy()}
                        onChange={setGitUrl}
                      >
                        <TextField.Input placeholder="https://github.com/owner/skills.git" />
                      </FormField>
                      <div class="settings-install-actions">
                        <SelectField
                          fieldLabel="安装到"
                          label="技能安装位置"
                          value={directory() ? scope() : 'user'}
                          disabled={request.busy()}
                          onChange={setScope}
                          options={[
                            ...(directory() ? [{ value: 'project', label: '当前项目' }] : []),
                            { value: 'user', label: '用户目录' },
                          ]}
                        />
                        <Button
                          class="secondary-button"
                          type="button"
                          onClick={installSkills}
                          disabled={!gitUrl().trim()}
                        >
                          <Show when={installing()}>
                            <Spinner />
                          </Show>
                          安装技能
                        </Button>
                      </div>
                      <p class="settings-field-hint">
                        {scope() === 'project' && directory()
                          ? `${directory()}/.agents/skills`
                          : '~/.agents/skills'}
                      </p>
                    </div>
                  </Show>
                  <For each={skillNames()} fallback={<p class="settings-empty">没有发现技能。</p>}>
                    {(name) => (
                      <SkillRow
                        skill={skills().find((skill) => skill.name === name)!}
                        enabled={!disabled().includes(name)}
                        disabled={request.busy()}
                        onToggle={(enabled) =>
                          setDisabled((values) =>
                            enabled ? values.filter((item) => item !== name) : [...values, name],
                          )
                        }
                      />
                    )}
                  </For>
                </div>
              </Tabs.Content>
            </Tabs>
          </fieldset>
          <Show when={props.footerMount}>
            {(mount) => (
              <Portal mount={mount()}>
                <div class="settings-save" data-docked>
                  <div class="settings-feedback">
                    <Show when={dirty()}>
                      <span class={styles.unsaved} role="status">
                        有未保存的更改
                      </span>
                    </Show>
                    <SettingsFeedback {...request} />
                  </div>
                  <Button
                    class="primary-button"
                    type="submit"
                    form="extensions-form"
                    disabled={request.busy()}
                  >
                    <Show when={saving()}>
                      <Spinner />
                    </Show>
                    {saving() ? '正在保存…' : '保存扩展配置'}
                  </Button>
                </div>
              </Portal>
            )}
          </Show>
        </form>
      </Show>
    </div>
  );
}

function ServerEditor(props: {
  server: EditableServer;
  disabled: boolean;
  onChange: (change: Partial<EditableServer>) => void;
  onRemove: () => void;
}) {
  return (
    <ExtensionRow
      class="mcp-setting"
      name={props.server.name || '新 MCP 服务'}
      switchLabel={`启用 MCP ${props.server.name || '新服务'}`}
      enabled={props.server.enabled}
      disabled={props.disabled}
      defaultExpanded={!props.server.name}
      onToggle={(enabled) => props.onChange({ enabled })}
    >
      <div class={styles.serverContent}>
        <div class="settings-field-grid">
          <FormField
            label="服务名称"
            accessibleLabel="MCP 名称"
            value={props.server.name}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ name: value })}
          >
            <TextField.Input placeholder="例如 filesystem" />
          </FormField>
          <FormField
            label="启动命令"
            accessibleLabel="MCP 启动命令"
            value={props.server.command}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ command: value })}
          >
            <TextField.Input placeholder="例如 npx 或 uvx" />
          </FormField>
        </div>
        <SettingsAdvanced label="参数与环境变量">
          <div class="settings-field-grid">
            <FormField
              label="启动参数（JSON 数组）"
              accessibleLabel="MCP 参数"
              value={props.server.argsText ?? JSON.stringify(props.server.args, null, 2)}
              disabled={props.disabled}
              onChange={(value) => props.onChange({ argsText: value })}
            >
              <TextField.TextArea rows="3" spellcheck={false} />
            </FormField>
            <FormField
              label="环境变量（JSON 对象）"
              accessibleLabel="MCP 环境变量"
              value={props.server.envText ?? JSON.stringify(props.server.env ?? {}, null, 2)}
              disabled={props.disabled}
              onChange={(value) => props.onChange({ envText: value })}
            >
              <TextField.TextArea rows="3" spellcheck={false} />
            </FormField>
          </div>
        </SettingsAdvanced>
        <IconButton
          portalMount={() => document.getElementById('settings-dialog') ?? undefined}
          class="icon-button danger-text"
          type="button"
          aria-label="移除 MCP"
          tooltip="移除 MCP 服务"
          onClick={props.onRemove}
        >
          <Icon name="trash" />
        </IconButton>
      </div>
    </ExtensionRow>
  );
}

function SkillRow(props: {
  skill: Skill;
  enabled: boolean;
  disabled: boolean;
  onToggle: (enabled: boolean) => void;
}) {
  return (
    <ExtensionRow
      class="skill-setting"
      name={props.skill.name}
      summary={props.skill.description}
      switchLabel={`启用技能 ${props.skill.name}`}
      enabled={props.enabled}
      disabled={props.disabled}
      onToggle={props.onToggle}
    >
      <p class={`skill-description ${styles.description}`}>{props.skill.description}</p>
    </ExtensionRow>
  );
}

function ExtensionRow(props: {
  class: string;
  name: string;
  summary?: string;
  switchLabel: string;
  enabled: boolean;
  disabled: boolean;
  defaultExpanded?: boolean;
  onToggle: (enabled: boolean) => void;
  children: JSX.Element;
}) {
  const [expanded, setExpanded] = createSignal(props.defaultExpanded ?? false);
  return (
    <Collapsible
      class={`${props.class} ${styles.item}`}
      open={expanded()}
      onOpenChange={setExpanded}
      forceMount
    >
      <SettingsDisclosureRow
        variant="preview"
        label={`${expanded() ? '收起' : '展开'} ${props.name} 详情`}
        summary={props.summary}
        action={
          <SwitchField
            label={props.switchLabel}
            checked={props.enabled}
            disabled={props.disabled}
            onChange={props.onToggle}
          />
        }
      >
        <strong class={styles.name}>{props.name}</strong>
      </SettingsDisclosureRow>
      <Collapsible.Content hidden={!expanded()}>{props.children}</Collapsible.Content>
    </Collapsible>
  );
}
