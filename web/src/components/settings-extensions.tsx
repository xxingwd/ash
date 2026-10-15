import { Button } from '@kobalte/core/button';
import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { api } from '../api';
import { header, ui } from '../store';
import { useSettingsRequest, type ExtensionConfiguration, type McpServer, type Skill } from '../settings-api';
import { RestartNotice, SettingsFeedback } from './settings-models';
import { Icon, Spinner } from './icon';

type EditableServer = McpServer & { argsText?: string; envText?: string };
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
  const directory = createMemo(() => {
    header.version();
    return ui.project?.directory;
  });
  const indices = createMemo(() => servers().map((_, index) => index));
  async function load() {
    const result = await request.run(async (signal) => {
      const [config, skills] = await Promise.all([
        api<ExtensionConfiguration>('/api/settings/extensions', { signal }),
        api<Skill[]>(
          `/api/settings/skills${directory() ? `?directory=${encodeURIComponent(directory()!)}` : ''}`,
          { signal },
        ),
      ]);
      return { config, skills };
    });
    if (result) {
      setServers(result.config.mcp_servers);
      setDisabled(result.config.disabled_skills);
      setSkills(result.skills);
      setLoaded(true);
    }
  }
  onMount(() => void load());
  function update(index: number, change: Partial<EditableServer>) {
    setServers((values) => values.map((value, i) => (i === index ? { ...value, ...change } : value)));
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
          name,
          command: server.command as string,
          args: jsonArgs(JSON.stringify(server.args ?? [])),
          env: jsonObject(JSON.stringify(server.env ?? {})),
          enabled: true,
        };
      });
      const duplicates = incoming.find((item) => servers().some((server) => server.name === item.name));
      if (duplicates) throw new Error(`MCP 服务 ${duplicates.name} 已存在。`);
      setServers((values) => [...values, ...incoming]);
      setImportText('');
      request.setError('');
      request.setMessage('已导入，请保存扩展配置。');
    } catch (cause) {
      request.setError(cause instanceof Error ? cause.message : 'MCP 配置格式错误。');
    }
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    const result = await request.run(async (signal) => {
      const config: ExtensionConfiguration = {
        mcp_servers: servers().map((server) => ({
          name: server.name.trim(),
          command: server.command.trim(),
          enabled: server.enabled,
          args: server.argsText === undefined ? server.args : jsonArgs(server.argsText),
          env: server.envText === undefined ? server.env : jsonObject(server.envText),
        })),
        disabled_skills: disabled(),
      };
      await api('/api/settings/extensions', { method: 'PUT', signal, body: config });
      return config;
    });
    if (result) {
      setServers(result.mcp_servers);
      request.setMessage('扩展配置已保存，重启 Ash 后生效。');
    }
  }
  return (
    <div>
      <RestartNotice />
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
              <Button
                class="secondary-button"
                type="button"
                onClick={() =>
                  setServers((values) => [
                    ...values,
                    { name: '', command: '', args: [], env: null, enabled: true },
                  ])
                }
              >
                <Icon name="plus" />
                添加 MCP
              </Button>
            </div>
            <p class="empty-copy">通过启动命令连接 stdio MCP 服务，将其工具提供给 Agent。</p>
            <For each={indices()} fallback={<p class="settings-empty">尚未配置 MCP 服务。</p>}>
              {(index) => (
                <div class="settings-card">
                  <div class="settings-card-heading">
                    <label class="settings-check">
                      <input
                        type="checkbox"
                        checked={servers()[index]!.enabled}
                        onChange={(e) => update(index, { enabled: e.currentTarget.checked })}
                      />
                      启用服务
                    </label>
                    <Button
                      class="quiet-button danger-text"
                      type="button"
                      onClick={() => setServers((values) => values.filter((_, i) => i !== index))}
                    >
                      移除
                    </Button>
                  </div>
                  <label>
                    服务名称
                    <input
                      required
                      aria-label={`MCP ${index + 1} 名称`}
                      value={servers()[index]!.name}
                      onInput={(e) => update(index, { name: e.currentTarget.value })}
                      placeholder="例如 filesystem"
                    />
                  </label>
                  <label>
                    启动命令
                    <input
                      required
                      aria-label={`MCP ${index + 1} 启动命令`}
                      value={servers()[index]!.command}
                      onInput={(e) => update(index, { command: e.currentTarget.value })}
                      placeholder="例如 npx 或 uvx"
                    />
                  </label>
                  <label>
                    启动参数（JSON 数组）
                    <textarea
                      aria-label={`MCP ${index + 1} 参数`}
                      rows="3"
                      spellcheck={false}
                      value={servers()[index]!.argsText ?? JSON.stringify(servers()[index]!.args, null, 2)}
                      onInput={(e) => update(index, { argsText: e.currentTarget.value })}
                      placeholder={'["-y", "@modelcontextprotocol/server-filesystem", "/path/to/project"]'}
                    />
                  </label>
                  <label>
                    环境变量（JSON 对象）
                    <textarea
                      aria-label={`MCP ${index + 1} 环境变量`}
                      rows="3"
                      spellcheck={false}
                      value={
                        servers()[index]!.envText ?? JSON.stringify(servers()[index]!.env ?? {}, null, 2)
                      }
                      onInput={(e) => update(index, { envText: e.currentTarget.value })}
                    />
                  </label>
                </div>
              )}
            </For>
            <details class="settings-card">
              <summary>导入 MCP 配置</summary>
              <label>
                配置 JSON
                <textarea
                  aria-label="导入 MCP 配置 JSON"
                  rows="5"
                  spellcheck={false}
                  value={importText()}
                  onInput={(e) => setImportText(e.currentTarget.value)}
                  placeholder={
                    '{"mcpServers":{"filesystem":{"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem","/path"]}}}'
                  }
                />
              </label>
              <Button
                class="secondary-button"
                type="button"
                disabled={!importText().trim()}
                onClick={importServers}
              >
                导入配置
              </Button>
            </details>
            <div class="settings-section-title">
              <h4>技能</h4>
              <span>{skills().length}</span>
            </div>
            <p class="empty-copy">
              将技能目录（含 SKILL.md）放到 ~/.agents/skills 或项目的 .agents/skills
              中。这里控制全局启用状态。
            </p>
            <For each={skills()} fallback={<p class="settings-empty">没有发现技能。</p>}>
              {(skill) => (
                <label class="skill-setting settings-check">
                  <input
                    type="checkbox"
                    checked={!disabled().includes(skill.name)}
                    onChange={(e) =>
                      setDisabled((values) =>
                        e.currentTarget.checked
                          ? values.filter((name) => name !== skill.name)
                          : [...values, skill.name],
                      )
                    }
                  />
                  <span>
                    <strong>{skill.name}</strong>
                    <small>{skill.description}</small>
                  </span>
                </label>
              )}
            </For>
          </fieldset>
          <SettingsFeedback {...request} />
          <div class="settings-save">
            <Button class="primary-button" type="submit" disabled={request.busy()}>
              <Show when={request.busy()}>
                <Spinner />
              </Show>
              {request.busy() ? '正在保存…' : '保存扩展配置'}
            </Button>
          </div>
        </form>
      </Show>
    </div>
  );
}
