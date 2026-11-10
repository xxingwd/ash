import { ScrollArea } from './scroll-area';
import { IconButton } from './icon-button';
import { FormField } from './form-field';
import { SettingsAdvanced } from './settings-advanced';
import { TextField } from '@kobalte/core/text-field';
import { NumberField } from '@kobalte/core/number-field';
import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { v4 as newId } from 'uuid';
import { api } from '../api';
import { actions } from '../actions';
import {
  loadProviders,
  protocols,
  readModelOptions,
  useSettingsRequest,
  type ModelDefinition,
  type Protocol,
  type ProviderDefinition,
} from '../settings-api';
import { Icon, Spinner } from './icon';
import { SelectField } from './select-field';

const protocolOptions = protocols.map((protocol) => ({ value: protocol.id, label: protocol.label }));

type ModelDraft = ModelDefinition & { key: string; id: string };
type ProviderDraft = Omit<ProviderDefinition, 'models'> & {
  key: string;
  id: string;
  fresh: boolean;
  models: ModelDraft[];
};
const modelDraft = (id = '', protocol: Protocol = 'openai'): ModelDraft => ({
  key: newId(),
  id,
  protocol,
  endpoint: null,
  name: null,
  context_window: null,
  options: {},
});

export function SettingsFeedback(props: ReturnType<typeof useSettingsRequest>) {
  return (
    <>
      <Show when={props.error()}>
        <p class="form-error" role="alert">
          {props.error()}
        </p>
      </Show>
      <Show when={props.message()}>
        <p class="settings-success" role="status">
          {props.message()}
        </p>
      </Show>
    </>
  );
}

export function ModelsSettings() {
  const request = useSettingsRequest();
  const [providers, setProviders] = createSignal<ProviderDraft[]>([]);
  const [loaded, setLoaded] = createSignal(false);
  const keys = createMemo(() => providers().map((p) => p.key));
  async function load() {
    const result = await request.run(loadProviders);
    if (result) {
      setProviders(
        Object.entries(result).map(([id, p]) => ({
          ...p,
          id,
          key: newId(),
          fresh: false,
          models: Object.entries(p.models).map(([id, m]) => ({ ...m, id, key: newId() })),
        })),
      );
      setLoaded(true);
    }
  }
  onMount(() => void load());
  function update(key: string, change: Partial<ProviderDraft>) {
    setProviders((values) => values.map((p) => (p.key === key ? { ...p, ...change } : p)));
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    const result = await request.run(async (signal) => {
      const entries = providers().map((p) => {
        const id = p.id.trim();
        if (!id || id.includes('/')) throw new Error('供应商名称不能为空，且不能包含 /。');
        const models = p.models.map((m) => {
          if (!m.id.trim()) throw new Error(`${id} 的模型 ID 不能为空。`);
          if (m.context_window !== null && (!Number.isSafeInteger(m.context_window) || m.context_window < 1))
            throw new Error(`${id}/${m.id.trim()} 的上下文窗口必须是正整数。`);
          return [
            m.id.trim(),
            {
              protocol: m.protocol,
              endpoint: m.endpoint?.trim() || null,
              name: m.name?.trim() || null,
              context_window: m.context_window,
              options: m.optionsText === undefined ? m.options : readModelOptions(m.optionsText),
            },
          ] as const;
        });
        if (new Set(models.map(([id]) => id)).size !== models.length)
          throw new Error(`${id} 的模型 ID 不能重复。`);
        return [
          id,
          {
            base_url: p.base_url?.trim() || null,
            api_key: p.api_key?.trim() || null,
            models: Object.fromEntries(models),
          },
        ] as const;
      });
      if (new Set(entries.map(([id]) => id)).size !== entries.length) throw new Error('供应商名称不能重复。');
      await api('/api/settings/models', {
        method: 'PUT',
        signal,
        body: { providers: Object.fromEntries(entries) },
      });
      return loadProviders(signal);
    });
    if (result) {
      setProviders((values) =>
        values.map((p) => ({
          ...p,
          id: p.id.trim(),
          fresh: false,
          api_key: '',
          has_api_key: result[p.id.trim()]?.has_api_key ?? false,
        })),
      );
      request.setMessage('模型配置已保存并生效。');
      void actions.refreshModels();
    }
  }
  return (
    <div class="models-settings">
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
              正在加载模型配置…
            </Show>
            <SettingsFeedback {...request} />
          </div>
        }
      >
        <form onSubmit={save} aria-busy={request.busy()} noValidate>
          <fieldset disabled={request.busy()}>
            <For each={keys()} fallback={<p class="settings-empty">还没有供应商，从下方添加连接和模型。</p>}>
              {(key) => (
                <ProviderEditor
                  provider={providers().find((p) => p.key === key)!}
                  onChange={(change) => update(key, change)}
                  onRemove={() => setProviders((values) => values.filter((p) => p.key !== key))}
                  request={request}
                />
              )}
            </For>
            <Button
              class="settings-add-row"
              type="button"
              onClick={() =>
                setProviders((values) => [
                  ...values,
                  {
                    key: newId(),
                    id: '',
                    fresh: true,
                    base_url: '',
                    api_key: '',
                    has_api_key: false,
                    models: [],
                  },
                ])
              }
            >
              <Icon name="plus" />
              添加供应商
            </Button>
          </fieldset>
          <div class="settings-save">
            <div class="settings-feedback">
              <SettingsFeedback {...request} />
            </div>
            <Button class="primary-button" type="submit" disabled={request.busy()}>
              <Show when={request.busy()}>
                <Spinner />
              </Show>
              {request.busy() ? '正在保存…' : '保存模型配置'}
            </Button>
          </div>
        </form>
      </Show>
    </div>
  );
}

function ProviderEditor(props: {
  provider: ProviderDraft;
  onChange: (change: Partial<ProviderDraft>) => void;
  onRemove: () => void;
  request: ReturnType<typeof useSettingsRequest>;
}) {
  const [expanded, setExpanded] = createSignal(true);
  const [remote, setRemote] = createSignal<{ id: string }[]>([]);
  const [query, setQuery] = createSignal('');
  const [selectedProtocol, setProtocol] = createSignal<Protocol>();
  const protocol = () => selectedProtocol() ?? props.provider.models[0]?.protocol ?? 'openai';
  const [showRemote, setShowRemote] = createSignal(false);
  const modelKeys = createMemo(() => props.provider.models.map((m) => m.key));
  const updateModel = (key: string, change: Partial<ModelDraft>) =>
    props.onChange({ models: props.provider.models.map((m) => (m.key === key ? { ...m, ...change } : m)) });
  function addModel(id = '') {
    if (id && props.provider.models.some((m) => m.id === id)) return;
    props.onChange({ models: [...props.provider.models, modelDraft(id, protocol())] });
  }
  async function discover() {
    setShowRemote(true);
    const result = await props.request.run((signal) =>
      api<{ id: string }[]>('/api/settings/models/discover', {
        method: 'POST',
        signal,
        body: {
          provider: props.provider.id.trim(),
          base_url: props.provider.base_url?.trim() || null,
          api_key: props.provider.api_key?.trim() || null,
          protocol: protocol(),
        },
      }),
    );
    if (result) {
      setRemote(result);
      if (!result.length) props.request.setMessage('供应商没有返回可用模型，可手动添加。');
    }
  }
  return (
    <Collapsible
      as="section"
      class="provider-section"
      open={expanded()}
      onOpenChange={setExpanded}
      forceMount
    >
      <div class="provider-heading">
        <Collapsible.Trigger class="provider-trigger" type="button">
          <Icon name="chevron" />
          <strong>{props.provider.id || '新供应商'}</strong>
          <span>{props.provider.models.length} 个模型</span>
        </Collapsible.Trigger>
        <IconButton
          portalMount={() => document.getElementById('settings-dialog') ?? undefined}
          class="icon-button"
          type="button"
          aria-label="拉取模型"
          tooltip="拉取模型"
          onClick={discover}
        >
          <Icon name="refresh" />
        </IconButton>
        <IconButton
          portalMount={() => document.getElementById('settings-dialog') ?? undefined}
          class="icon-button danger-text"
          type="button"
          aria-label="移除供应商"
          tooltip="移除供应商"
          onClick={props.onRemove}
        >
          <Icon name="trash" />
        </IconButton>
      </div>
      <Collapsible.Content class="provider-content" hidden={!expanded()}>
        <div class={`provider-fields${props.provider.fresh ? ' fresh' : ''}`}>
          <Show when={props.provider.fresh}>
            <FormField
              label="供应商名称"
              value={props.provider.id}
              disabled={props.request.busy()}
              onChange={(value) => props.onChange({ id: value })}
            >
              <TextField.Input placeholder="例如 openai" />
            </FormField>
          </Show>
          <FormField
            label="API 地址"
            accessibleLabel="供应商 API 地址"
            value={props.provider.base_url ?? ''}
            disabled={props.request.busy()}
            onChange={(value) => props.onChange({ base_url: value })}
          >
            <TextField.Input placeholder="留空使用官方地址" />
          </FormField>
          <FormField
            label="API 密钥"
            accessibleLabel="供应商 API 密钥"
            value={props.provider.api_key ?? ''}
            disabled={props.request.busy()}
            onChange={(value) => props.onChange({ api_key: value })}
          >
            <TextField.Input
              type="password"
              autocomplete="new-password"
              placeholder={props.provider.has_api_key ? '已配置，留空保留原密钥' : 'API Key 或 {env:变量名}'}
            />
          </FormField>
        </div>
        <div class="model-list">
          <For each={modelKeys()} fallback={<p class="settings-empty">暂无模型</p>}>
            {(key) => (
              <ModelEditor
                model={props.provider.models.find((m) => m.key === key)!}
                disabled={props.request.busy()}
                onChange={(change) => updateModel(key, change)}
                onRemove={() =>
                  props.onChange({ models: props.provider.models.filter((m) => m.key !== key) })
                }
              />
            )}
          </For>
          <Button class="settings-add-row" type="button" onClick={() => addModel()}>
            <Icon name="plus" />
            添加模型
          </Button>
        </div>
        <Show when={showRemote()}>
          <div class="remote-models">
            <div class="settings-field-grid">
              <label>
                拉取协议
                <SelectField
                  label="拉取协议"
                  value={protocol()}
                  disabled={props.request.busy()}
                  onChange={(value) => setProtocol(value as Protocol)}
                  options={protocolOptions}
                />
              </label>
              <FormField
                label="筛选模型"
                accessibleLabel="筛选拉取的模型"
                value={query()}
                disabled={props.request.busy()}
                onChange={setQuery}
              >
                <TextField.Input />
              </FormField>
            </div>
            <ScrollArea class="remote-model-list" aria-label="发现的模型" tabIndex={0}>
              <For each={remote().filter((m) => m.id.toLowerCase().includes(query().toLowerCase()))}>
                {(m) => (
                  <div>
                    <span>{m.id}</span>
                    <IconButton
                      portalMount={() => document.getElementById('settings-dialog') ?? undefined}
                      class="icon-button"
                      type="button"
                      aria-label={
                        props.provider.models.some((added) => added.id === m.id) ? '已添加' : '添加'
                      }
                      tooltip="添加模型"
                      disabled={props.provider.models.some((added) => added.id === m.id)}
                      onClick={() => addModel(m.id)}
                    >
                      <Icon
                        name={props.provider.models.some((added) => added.id === m.id) ? 'check' : 'plus'}
                      />
                    </IconButton>
                  </div>
                )}
              </For>
            </ScrollArea>
          </div>
        </Show>
      </Collapsible.Content>
    </Collapsible>
  );
}

function ModelEditor(props: {
  model: ModelDraft;
  disabled: boolean;
  onChange: (change: Partial<ModelDraft>) => void;
  onRemove: () => void;
}) {
  const [expanded, setExpanded] = createSignal(!props.model.id);
  return (
    <Collapsible class="model-editor" open={expanded()} onOpenChange={setExpanded} forceMount>
      <div class="settings-item-row">
        <Collapsible.Trigger class="settings-item-trigger" type="button">
          <Icon name="chevron" />
          <span class="model-identity">
            <strong>{props.model.name || props.model.id || '新模型'}</strong>
            <Show when={props.model.name && props.model.name !== props.model.id}>
              <small>{props.model.id}</small>
            </Show>
          </span>
          <span class="model-protocol">{protocols.find((p) => p.id === props.model.protocol)?.label}</span>
        </Collapsible.Trigger>
        <IconButton
          portalMount={() => document.getElementById('settings-dialog') ?? undefined}
          class="icon-button danger-text"
          type="button"
          aria-label="移除模型"
          tooltip="移除模型"
          onClick={props.onRemove}
        >
          <Icon name="trash" />
        </IconButton>
      </div>
      <Collapsible.Content class="model-editor-content" hidden={!expanded()}>
        <div class="model-primary-fields">
          <FormField
            label="模型 ID"
            value={props.model.id}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ id: value })}
          >
            <TextField.Input placeholder="供应商的模型 ID" />
          </FormField>
          <FormField
            label="显示名称"
            accessibleLabel="模型显示名称"
            value={props.model.name ?? ''}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ name: value })}
          >
            <TextField.Input placeholder="留空使用模型 ID" />
          </FormField>
          <label>
            协议
            <SelectField
              label="模型协议"
              value={props.model.protocol}
              disabled={props.disabled}
              onChange={(value) => props.onChange({ protocol: value as Protocol })}
              options={protocolOptions}
            />
          </label>
          <FormField
            label="请求地址（可选）"
            accessibleLabel="模型请求地址"
            value={props.model.endpoint ?? ''}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ endpoint: value })}
          >
            <TextField.Input placeholder="留空使用供应商地址和协议默认路径" />
          </FormField>
          <NumberField
            class="form-field"
            value={props.model.context_window?.toString() ?? ''}
            disabled={props.disabled}
            minValue={1}
            step={1}
            format={false}
            changeOnWheel={false}
            onChange={(value) => props.onChange({ context_window: value ? Number(value) : null })}
          >
            <NumberField.Label aria-label="模型上下文窗口">上下文窗口（tokens）</NumberField.Label>
            <NumberField.Input placeholder="使用默认值" />
          </NumberField>
        </div>
        <SettingsAdvanced label="高级参数">
          <FormField
            label="模型参数（JSON）"
            accessibleLabel="模型参数"
            value={props.model.optionsText ?? JSON.stringify(props.model.options, null, 2)}
            disabled={props.disabled}
            onChange={(value) => props.onChange({ optionsText: value })}
          >
            <TextField.TextArea rows="3" spellcheck={false} />
          </FormField>
        </SettingsAdvanced>
      </Collapsible.Content>
    </Collapsible>
  );
}
