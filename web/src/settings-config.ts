export type Protocol = 'openai' | 'openai-responses' | 'anthropic';
export const protocols: { id: Protocol; label: string }[] = [
  { id: 'openai', label: 'OpenAI Chat Completions' },
  { id: 'openai-responses', label: 'OpenAI Responses' },
  { id: 'anthropic', label: 'Anthropic Messages' },
];
export type ModelDefinition = {
  protocol: Protocol;
  endpoint: string | null;
  name: string | null;
  context_window: number | null;
  options: Record<string, unknown>;
  optionsText?: string;
};
export type ProviderDefinition = {
  base_url: string | null;
  api_key?: string | null;
  has_api_key: boolean;
  models: Record<string, ModelDefinition>;
};
export type McpServer = {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string> | null;
  enabled: boolean;
};
export type ExtensionConfiguration = { mcp_servers: McpServer[]; disabled_skills: string[] };
export type Skill = { name: string; description: string };

export function readModelOptions(value: string): Record<string, unknown> {
  const options: unknown = JSON.parse(value || '{}');
  if (!options || typeof options !== 'object' || Array.isArray(options))
    throw new Error('模型参数需要是 JSON 对象。');
  return options as Record<string, unknown>;
}

/** Both editors use the same normalization and duplicate checks before replacing configuration. */
export function serializeProviders(
  providers: Array<{
    id: string;
    base_url: string | null;
    api_key?: string | null;
    models: Array<ModelDefinition & { id: string }>;
  }>,
) {
  const entries = providers.map((provider) => {
    const id = provider.id.trim();
    if (!id || id.includes('/')) throw new Error('供应商名称不能为空，且不能包含 /。');
    const models = provider.models.map((model) => {
      if (!model.id.trim()) throw new Error(`${id} 的模型 ID 不能为空。`);
      if (
        model.context_window !== null &&
        (!Number.isSafeInteger(model.context_window) || model.context_window < 1)
      )
        throw new Error(`${id}/${model.id.trim()} 的上下文窗口必须是正整数。`);
      return [
        model.id.trim(),
        {
          protocol: model.protocol,
          endpoint: model.endpoint?.trim() || null,
          name: model.name?.trim() || null,
          context_window: model.context_window,
          options: model.optionsText === undefined ? model.options : readModelOptions(model.optionsText),
        },
      ] as const;
    });
    if (new Set(models.map(([id]) => id)).size !== models.length)
      throw new Error(`${id} 的模型 ID 不能重复。`);
    return [
      id,
      {
        base_url: provider.base_url?.trim() || null,
        api_key: provider.api_key?.trim() || null,
        models: Object.fromEntries(models),
      },
    ] as const;
  });
  if (new Set(entries.map(([id]) => id)).size !== entries.length) throw new Error('供应商名称不能重复。');
  return Object.fromEntries(entries);
}

export function jsonObject(value: string): Record<string, string> | null {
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
export function jsonArgs(value: string): string[] {
  const parsed: unknown = JSON.parse(value || '[]');
  if (!Array.isArray(parsed) || parsed.some((value) => typeof value !== 'string'))
    throw new Error('启动参数需要是字符串组成的 JSON 数组。');
  return parsed as string[];
}

export function importMcpServers(value: string, existing: McpServer[]): McpServer[] {
  const parsed: unknown = JSON.parse(value);
  if (
    !parsed ||
    typeof parsed !== 'object' ||
    !('mcpServers' in parsed) ||
    !parsed.mcpServers ||
    typeof parsed.mcpServers !== 'object' ||
    Array.isArray(parsed.mcpServers)
  )
    throw new Error('请粘贴包含 mcpServers 的 MCP 配置。');
  return Object.entries(parsed.mcpServers).map(([name, raw]) => {
    if (existing.some((server) => server.name === name)) throw new Error(`MCP 服务 ${name} 已存在。`);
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
}
