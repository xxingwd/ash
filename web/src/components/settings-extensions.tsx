import { IconButton } from './icon-button';
import { CheckField } from './check-field';
import { FormField } from './form-field';
import { SettingsAdvanced } from './settings-advanced';
import { TextField } from '@kobalte/core/text-field';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { v4 as newId } from 'uuid';
import { api } from '../api';
import { header, openedProject } from '../store';
import { useSettingsRequest, type ExtensionConfiguration, type McpServer, type Skill } from '../settings-api';
import { SettingsFeedback } from './settings-models';
import { Icon, Spinner } from './icon';
import { SelectField } from './select-field';

type EditableServer = McpServer & { key: string; argsText?: string; envText?: string };
function jsonObject(value: string): Record<string, string> | null {
  const parsed: unknown = JSON.parse(value || '{}');
  if (parsed === null) return null;
  if (
    !parsed ||
    typeof parsed !== 'object' ||
    Array.isArray(parsed) ||
    Object.values(parsed).some((value) => typeof value !== 'string')
  )
    throw new Error('环境变量需要是值为字符串的 JSON 对象。');
  return parsed as Record<string, string>;
}
function jsonArgs(value: string): string[] {
  const parsed: unknown = JSON.parse(value || '[]');
  if (!Array.isArray(parsed) || parsed.some((value) => typeof value !== 'string'))
    throw new Error('启动参数需要是字符串组成的 JSON 数组。');
  return parsed as string[];
}
export function ExtensionsSettings() {
  const request = useSettingsRequest();
  const [loaded, setLoaded] = createSignal(false);
  const [servers, setServers] = createSignal<EditableServer[]>([]);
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
      setServers(result.config.mcp_servers.map((s) => ({ ...s, key: newId() })));
      setDisabled(result.config.disabled_skills);
      setSkills(result.skills);
      setLoaded(true);
    }
  }
  onMount(() => void load());
  function update(key: string, change: Partial<EditableServer>) {
    setServers((values) => values.map((s) => (s.key === key ? { ...s, ...change } : s)));
  }
  function importServers() {
    try {
      const parsed: unknown = JSON.parse(importText());
      if (
        !parsed ||
        typeof parsed !== 'object' ||
        !('mcpServers' in parsed) ||
        !parsed.mcpServers ||
        typeof parsed.mcpServers !== 'object' ||
        Array.isArray(parsed.mcpServers)
      )
        throw new Error('请粘贴包含 mcpServers 的 MCP 配置。');
      const incoming = Object.entries(parsed.mcpServers).map(([name, raw]) => {
        if (!raw || typeof raw !== 'object' || !('command' in raw) || typeof raw.command !== 'string')
          throw new Error(`${name} 缺少启动命令。目前支持 stdio MCP 服务。`);
        const server = raw as Record<string, unknown>;
        return {
          key: newId(),
          name,
          command: server.command as string,
          args: jsonArgs(JSON.stringify(server.args ?? [])),
          env: jsonObject(JSON.stringify(server.env ?? {})),
          enabled: true,
        };
      });
      const duplicate = incoming.find((item) => servers().some((s) => s.name === item.name));
      if (duplicate) throw new Error(`MCP 服务 ${duplicate.name} 已存在。`);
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
    if (result) request.setMessage('扩展配置已保存，后续执行立即使用新配置。');
  }
  async function refreshSkills() {
    const result = await request.run(async (signal) => {
      await api('/api/settings/skills/reload', { method: 'POST', signal });
      return api<Skill[]>(skillUrl(), { signal });
    });
    if (result) {
      setSkills(result);
      request.setMessage('技能已重新加载。');
    }
  }
  async function installSkills() {
    const result = await request.run(async (signal) => {
      const installed = await api<{ names: string[]; directory: string }>('/api/settings/skills', {
        method: 'POST',
        signal,
        body: { url: gitUrl().trim(), directory: scope() === 'project' ? (directory() ?? null) : null },
      });
      const skills = await api<Skill[]>(skillUrl(), { signal });
      return { installed, skills };
    });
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
          <div class="settings-loading">
            <Show
              when={request.busy()}
              fallback={
                <Button class="secondary-button" onClick={load}>
                  重新加载
                </Button>
              }
            >
              <Spinner />
              正在加载扩展…
            </Show>
            <SettingsFeedback {...request} />
          </div>
        }
      >
        <form onSubmit={save} aria-busy={request.busy()}>
          <fieldset disabled={request.busy()}>
            <div class="settings-section-title">
              <h4>MCP 服务</h4>
              <span>{servers().length} 个</span>
            </div>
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
              <Button
                class="settings-add-row"
                type="button"
                onClick={() =>
                  setServers((values) => [
                    ...values,
                    { key: newId(), name: '', command: '', args: [], env: null, enabled: true },
                  ])
                }
              >
                <Icon name="plus" />
                添加 MCP
              </Button>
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
            <div class="settings-section-title">
              <h4>技能</h4>
              <div class="settings-heading-actions">
                <span>{skills().length} 个</span>
                <IconButton
                  portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                  class="icon-button"
                  type="button"
                  aria-label="刷新技能"
                  tooltip="重新加载本地技能"
                  onClick={refreshSkills}
                >
                  <Icon name="refresh" />
                </IconButton>
              </div>
            </div>
            <div class="settings-list">
              <For each={skills()} fallback={<p class="settings-empty">没有发现技能。</p>}>
                {(skill) => (
                  <SkillRow
                    skill={skill}
                    enabled={!disabled().includes(skill.name)}
                    disabled={request.busy()}
                    onToggle={(enabled) =>
                      setDisabled((values) =>
                        enabled ? values.filter((name) => name !== skill.name) : [...values, skill.name],
                      )
                    }
                  />
                )}
              </For>
              <Show
                when={!installOpen()}
                fallback={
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
                      <label>
                        安装到
                        <SelectField
                          label="技能安装位置"
                          value={directory() ? scope() : 'user'}
                          disabled={request.busy()}
                          onChange={setScope}
                          options={[
                            ...(directory() ? [{ value: 'project', label: '当前项目' }] : []),
                            { value: 'user', label: '用户目录' },
                          ]}
                        />
                      </label>
                      <Button
                        class="secondary-button"
                        type="button"
                        onClick={installSkills}
                        disabled={!gitUrl().trim()}
                      >
                        <Show when={request.busy()}>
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
                }
              >
                <Button class="settings-add-row" type="button" onClick={() => setInstallOpen(true)}>
                  <Icon name="plus" />
                  添加技能
                </Button>
              </Show>
            </div>
          </fieldset>
          <div class="settings-save">
            <div class="settings-feedback">
              <SettingsFeedback {...request} />
            </div>
            <Button class="primary-button" type="submit" disabled={request.busy()}>
              <Show when={request.busy()}>
                <Spinner />
              </Show>
              {request.busy() ? '正在处理…' : '保存扩展配置'}
            </Button>
          </div>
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
  const [expanded, setExpanded] = createSignal(!props.server.name);
  return (
    <Collapsible class="mcp-setting" open={expanded()} onOpenChange={setExpanded} forceMount>
      <div class="settings-item-row">
        <CheckField
          label={`启用 MCP ${props.server.name || '新服务'}`}
          checked={props.server.enabled}
          disabled={props.disabled}
          onChange={(enabled) => props.onChange({ enabled })}
        />
        <Collapsible.Trigger class="settings-item-trigger" type="button">
          <Icon name="chevron" />
          <strong>{props.server.name || '新 MCP 服务'}</strong>
        </Collapsible.Trigger>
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
      <Collapsible.Content class="settings-item-content" hidden={!expanded()}>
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
      </Collapsible.Content>
    </Collapsible>
  );
}

function SkillRow(props: {
  skill: Skill;
  enabled: boolean;
  disabled: boolean;
  onToggle: (enabled: boolean) => void;
}) {
  const [expanded, setExpanded] = createSignal(false);
  return (
    <Collapsible class="skill-setting" open={expanded()} onOpenChange={setExpanded} forceMount>
      <div class="settings-item-row">
        <CheckField
          class="settings-grow"
          label={props.skill.name}
          checked={props.enabled}
          disabled={props.disabled}
          onChange={props.onToggle}
        >
          <strong>{props.skill.name}</strong>
        </CheckField>
        <Collapsible.Trigger
          class="icon-button settings-detail-trigger"
          type="button"
          aria-label={`查看 ${props.skill.name} 详情`}
          title="查看技能详情"
        >
          <Icon name="chevron" />
        </Collapsible.Trigger>
      </div>
      <Collapsible.Content as="p" class="skill-description" hidden={!expanded()}>
        {props.skill.description}
      </Collapsible.Content>
    </Collapsible>
  );
}
