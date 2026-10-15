import { Button } from '@kobalte/core/button';
import { createSignal, For, onMount, Show } from 'solid-js';
import { api } from '../api';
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
export function RestartNotice() {
  return <p class="settings-note">保存后重启 Ash 生效。</p>;
}
export function ModelsSettings() {
  const request = useSettingsRequest();
  const [providers, setProviders] = createSignal<Record<string, ProviderDefinition>>({});
  const [loaded, setLoaded] = createSignal(false);
  const [selected, setSelected] = createSignal('');
  const [newProvider, setNewProvider] = createSignal('');
  const [newModel, setNewModel] = createSignal('');
  const [protocol, setProtocol] = createSignal<Protocol>('openai');
  const [remote, setRemote] = createSignal<{ id: string }[]>([]);
  const [remoteQuery, setRemoteQuery] = createSignal('');
  const current = () => providers()[selected()];
  async function load() {
    const result = await request.run(loadProviders);
    if (result) {
      setProviders(result);
      setSelected(Object.keys(result)[0] ?? '');
      setProtocol(Object.values(result[selected()]?.models ?? {})[0]?.protocol ?? 'openai');
      setLoaded(true);
    }
  }
  onMount(() => void load());
  function update(change: Partial<ProviderDefinition>) {
    setProviders((value) => ({ ...value, [selected()]: { ...value[selected()]!, ...change } }));
  }
  function updateModel(id: string, change: Partial<ModelDefinition>) {
    update({ models: { ...current()!.models, [id]: { ...current()!.models[id]!, ...change } } });
  }
  function addProvider() {
    const id = newProvider().trim();
    if (!id || id.includes('/')) {
      request.setError('供应商名称不能为空，且不能包含 /。');
      return;
    }
    if (Object.hasOwn(providers(), id)) {
      request.setError('供应商名称已存在。');
      return;
    }
    setProviders((value) => ({
      ...value,
      [id]: { base_url: '', api_key: '', has_api_key: false, models: {} },
    }));
    setSelected(id);
    setNewProvider('');
    setRemote([]);
    request.setError('');
  }
  function addModel(id: string) {
    id = id.trim();
    if (!id || !current()) return;
    if (Object.hasOwn(current()!.models, id)) {
      request.setError('此模型已添加。');
      return;
    }
    updateModel(id, { protocol: protocol(), name: null, context_window: null, options: {} });
    setNewModel('');
    request.setError('');
  }
  async function discover() {
    const provider = current();
    if (!provider) return;
    setRemote([]);
    const result = await request.run((signal) =>
      api<{ id: string }[]>('/api/settings/models/discover', {
        method: 'POST',
        signal,
        body: {
          provider: selected(),
          base_url: provider.base_url?.trim() || null,
          api_key: provider.api_key?.trim() || null,
          protocol: protocol(),
        },
      }),
    );
    if (result) {
      setRemote(result);
      setRemoteQuery('');
      if (!result.length) request.setMessage('供应商没有返回可用模型，可手动添加。');
    }
  }
  async function save(event: SubmitEvent) {
    event.preventDefault();
    const result = await request.run(async (signal) => {
      const entries = Object.entries(providers()).map(([id, provider]) => [
        id,
        {
          base_url: provider.base_url?.trim() || null,
          api_key: provider.api_key?.trim() || null,
          models: Object.fromEntries(
            Object.entries(provider.models).map(([id, model]) => {
              const options =
                model.optionsText === undefined ? model.options : readModelOptions(model.optionsText);
              return [
                id,
                {
                  protocol: model.protocol,
                  name: model.name?.trim() || null,
                  context_window: model.context_window,
                  options,
                },
              ];
            }),
          ),
        },
      ]);
      await api('/api/settings/models', {
        method: 'PUT',
        signal,
        body: { providers: Object.fromEntries(entries) },
      });
      return loadProviders(signal);
    });
    if (result) {
      setProviders(result);
      request.setMessage('模型配置已保存，重启 Ash 后生效。');
    }
  }
  function removeProvider() {
    const next = { ...providers() };
    delete next[selected()];
    setProviders(next);
    setSelected(Object.keys(next)[0] ?? '');
    setRemote([]);
  }
  return (
    <div class="models-settings">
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
              正在加载模型配置…
            </Show>
            <SettingsFeedback {...request} />
          </div>
        }
      >
        <form onSubmit={save} aria-busy={request.busy()}>
          <fieldset disabled={request.busy()}>
            <div class="settings-inline">
              <label class="settings-grow">
                添加供应商
                <input
                  aria-label="供应商名称"
                  value={newProvider()}
                  onInput={(e) => setNewProvider(e.currentTarget.value)}
                  placeholder="例如 openai、anthropic 或自定义名称"
                />
              </label>
              <Button class="secondary-button" type="button" onClick={addProvider}>
                <Icon name="plus" />
                添加
              </Button>
            </div>
            <Show when={Object.keys(providers()).length}>
              <label>
                供应商
                <select
                  aria-label="选择供应商"
                  value={selected()}
                  onChange={(e) => {
                    setSelected(e.currentTarget.value);
                    setRemote([]);
                    setNewModel('');
                    setProtocol(
                      Object.values(providers()[e.currentTarget.value]!.models)[0]?.protocol ?? 'openai',
                    );
                  }}
                >
                  <For each={Object.keys(providers())}>{(id) => <option value={id}>{id}</option>}</For>
                </select>
              </label>
            </Show>
            <Show when={current()}>
              <div class="settings-card">
                <div class="settings-card-heading">
                  <strong>{selected()}</strong>
                  <Button class="quiet-button danger-text" type="button" onClick={removeProvider}>
                    移除供应商
                  </Button>
                </div>
                <label>
                  API 地址
                  <input
                    type="url"
                    aria-label="供应商 API 地址"
                    placeholder="https://api.openai.com"
                    value={current()?.base_url ?? ''}
                    onInput={(e) => update({ base_url: e.currentTarget.value })}
                  />
                </label>
                <p class="empty-copy">填写服务根地址，留空使用所选协议的官方地址。Ash 自动追加 /v1 路径。</p>
                <label>
                  API 密钥
                  <input
                    type="password"
                    autocomplete="new-password"
                    aria-label="供应商 API 密钥"
                    placeholder={
                      current()?.has_api_key ? '已配置，留空保留原密钥' : 'API Key 或 {env:变量名}'
                    }
                    value={current()?.api_key ?? ''}
                    onInput={(e) => update({ api_key: e.currentTarget.value })}
                  />
                </label>
                <label>
                  添加模型使用的协议
                  <select
                    aria-label="模型默认协议"
                    value={protocol()}
                    onChange={(e) => setProtocol(e.currentTarget.value as Protocol)}
                  >
                    <For each={protocols}>{(p) => <option value={p.id}>{p.label}</option>}</For>
                  </select>
                </label>
                <div class="settings-inline">
                  <label class="settings-grow">
                    手动添加模型
                    <input
                      aria-label="新模型 ID"
                      placeholder="供应商的模型 ID"
                      value={newModel()}
                      onInput={(e) => setNewModel(e.currentTarget.value)}
                    />
                  </label>
                  <Button
                    class="secondary-button"
                    type="button"
                    onClick={() => addModel(newModel())}
                    disabled={!newModel().trim()}
                  >
                    添加模型
                  </Button>
                </div>
                <Button class="secondary-button" type="button" onClick={discover}>
                  <Icon name="refresh" />
                  {request.busy() ? '正在请求…' : '拉取模型'}
                </Button>
                <Show when={remote().length}>
                  <div class="remote-models">
                    <label>
                      筛选模型
                      <input
                        aria-label="筛选拉取的模型"
                        value={remoteQuery()}
                        onInput={(e) => setRemoteQuery(e.currentTarget.value)}
                      />
                    </label>
                    <div class="remote-model-list">
                      <For
                        each={remote().filter((model) =>
                          model.id.toLocaleLowerCase().includes(remoteQuery().toLocaleLowerCase()),
                        )}
                      >
                        {(model) => (
                          <div>
                            <span>{model.id}</span>
                            <Button
                              class="quiet-button"
                              type="button"
                              disabled={Object.hasOwn(current()?.models ?? {}, model.id)}
                              onClick={() => addModel(model.id)}
                            >
                              {Object.hasOwn(current()?.models ?? {}, model.id) ? '已添加' : '添加'}
                            </Button>
                          </div>
                        )}
                      </For>
                    </div>
                  </div>
                </Show>
              </div>
              <div class="settings-section-title">
                <h4>已配置模型</h4>
                <span>{Object.keys(current()?.models ?? {}).length}</span>
              </div>
              <For
                each={Object.keys(current()?.models ?? {})}
                fallback={<p class="settings-empty">还没有模型，可从供应商拉取或手动添加。</p>}
              >
                {(id) => (
                  <ModelEditor
                    id={id}
                    model={current()!.models[id]!}
                    onChange={(change) => updateModel(id, change)}
                    onRemove={() => {
                      const models = { ...current()!.models };
                      delete models[id];
                      update({ models });
                    }}
                  />
                )}
              </For>
            </Show>
          </fieldset>
          <SettingsFeedback {...request} />
          <div class="settings-save">
            <Button class="primary-button" type="submit" disabled={request.busy()}>
              <Show when={request.busy()}>
                <Spinner />
              </Show>
              {request.busy() ? '正在处理…' : '保存模型配置'}
            </Button>
          </div>
        </form>
      </Show>
    </div>
  );
}
function ModelEditor(props: {
  id: string;
  model: ModelDefinition;
  onChange: (change: Partial<ModelDefinition>) => void;
  onRemove: () => void;
}) {
  return (
    <details class="settings-card model-editor">
      <summary>
        <strong>{props.model.name || props.id}</strong>
        <small>{props.id}</small>
      </summary>
      <label>
        显示名称
        <input
          aria-label={`${props.id} 显示名称`}
          value={props.model.name ?? ''}
          onInput={(e) => props.onChange({ name: e.currentTarget.value })}
          placeholder={props.id}
        />
      </label>
      <label>
        协议
        <select
          aria-label={`${props.id} 协议`}
          value={props.model.protocol}
          onChange={(e) => props.onChange({ protocol: e.currentTarget.value as Protocol })}
        >
          <For each={protocols}>{(p) => <option value={p.id}>{p.label}</option>}</For>
        </select>
      </label>
      <label>
        上下文窗口（tokens）
        <input
          type="number"
          min="1"
          step="1"
          aria-label={`${props.id} 上下文窗口`}
          placeholder="使用默认值"
          value={props.model.context_window ?? ''}
          onInput={(e) =>
            props.onChange({ context_window: e.currentTarget.value ? Number(e.currentTarget.value) : null })
          }
        />
      </label>
      <label>
        模型参数（JSON）
        <textarea
          aria-label={`${props.id} 模型参数`}
          rows="4"
          spellcheck={false}
          value={props.model.optionsText ?? JSON.stringify(props.model.options, null, 2)}
          onInput={(e) => props.onChange({ optionsText: e.currentTarget.value })}
        />
      </label>
      <p class="empty-copy">可配置供应商支持的原生参数，例如 temperature、reasoning。</p>
      <Button class="quiet-button danger-text" type="button" onClick={props.onRemove}>
        移除模型
      </Button>
    </details>
  );
}
