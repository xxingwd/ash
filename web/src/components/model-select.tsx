import { Listbox } from '@kobalte/core/listbox';
import { Popover } from '@kobalte/core/popover';
import { Tabs } from '@kobalte/core/tabs';
import { createEffect, createMemo, createSignal, on, onCleanup, Show } from 'solid-js';
import type { ModelOption } from '../protocol';
import type { SessionSummary } from '../session-wire';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';
import { PickerSearch } from './picker-search';
import { SelectField } from './select-field';
import styles from './model-select.module.css';

export type ModelSelection =
  | { target: 'main'; model: string }
  | { target: 'child'; model: string | null }
  | { target: 'member'; model: string; member: SessionSummary };

const follow = { id: 'default', name: '跟随默认设置', provider: '', current: false, recent: false };

export function ModelPicker(props: {
  current?: string;
  options: ModelOption[];
  disabledTitle?: string;
  childModels?: { rootName?: string; model?: string; members: readonly SessionSummary[] };
  onChange: (choice: ModelSelection) => Promise<void>;
}) {
  const [open, setOpen] = createSignal(false);
  const [agent, setAgent] = createSignal('');
  const name = () => props.options.find((option) => option.id === props.current)?.name ?? props.current;
  const member = createMemo(() => props.childModels?.members.find((row) => row.id === agent()));
  const searchable = () => props.options.length > 6;
  const targets = createMemo(() => [
    { value: '', label: '新建子 Agent' },
    ...(props.childModels?.members ?? []).map((row) => ({ value: row.id, label: row.title || row.name })),
  ]);
  createEffect(() => {
    if (props.disabledTitle || (agent() && !member())) setOpen(false);
  });
  async function select(choice: ModelSelection) {
    if (!props.disabledTitle) await props.onChange(choice);
    setOpen(false);
  }
  const main = () => (
    <ModelList
      searchable={searchable()}
      current={props.current}
      options={props.options}
      onChange={(model) => void select({ target: 'main', model })}
    />
  );
  return (
    <Show when={props.options.length || props.current}>
      <div class="model-select">
        <Popover
          placement="top-start"
          gutter={8}
          open={open()}
          onOpenChange={(next) => {
            if (next) setAgent('');
            setOpen(next);
          }}
        >
          <Popover.Trigger
            class="model-trigger"
            aria-label="切换模型"
            title={props.disabledTitle ?? name()}
            disabled={!!props.disabledTitle}
          >
            <span>{name() ?? '选择模型'}</span>
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content class="picker-menu" aria-label="切换模型">
              <Show when={props.childModels} fallback={main()}>
                <Tabs class={styles.panels} defaultValue="main">
                  <Tabs.List class={styles.tabs} aria-label="模型用途">
                    <Tabs.Trigger class={styles.tab} value="main">
                      主模型
                    </Tabs.Trigger>
                    <Tabs.Trigger class={styles.tab} value="child">
                      子 Agent 模型
                    </Tabs.Trigger>
                  </Tabs.List>
                  <Tabs.Content class={styles.panel} value="main">
                    <Show when={targets().length > 1}>
                      <div class={styles.rootName} title={props.childModels?.rootName}>
                        当前会话 · {props.childModels?.rootName}
                      </div>
                    </Show>
                    {main()}
                  </Tabs.Content>
                  <Tabs.Content class={styles.panel} value="child">
                    <Show when={targets().length > 1}>
                      <SelectField
                        class={styles.target}
                        label="选择子 Agent"
                        options={targets()}
                        value={agent()}
                        onChange={setAgent}
                      />
                    </Show>
                    <ModelList
                      searchable={searchable()}
                      busy={!!member() && (member()?.status !== 'idle' || !!member()?.queued)}
                      target={agent()}
                      current={member()?.model ?? props.childModels?.model ?? follow.id}
                      options={member() ? props.options : [follow, ...props.options]}
                      onChange={(model) => {
                        const selected = member();
                        void select(
                          selected
                            ? { target: 'member', member: selected, model }
                            : { target: 'child', model: model === follow.id ? null : model },
                        );
                      }}
                    />
                  </Tabs.Content>
                </Tabs>
              </Show>
            </Popover.Content>
          </Popover.Portal>
        </Popover>
      </div>
    </Show>
  );
}

function ModelList(props: {
  target?: string;
  searchable: boolean;
  busy?: boolean;
  current?: string;
  options: ModelOption[];
  onChange: (model: string) => void;
}) {
  const choices = createMemo(() => {
    const current = props.current;
    return !current || props.options.some((option) => option.id === current)
      ? props.options
      : [
          { id: current, name: current, provider: current.split('/')[0], current: true, recent: false },
          ...props.options,
        ];
  });
  const [query, setQuery] = createSignal('');
  createEffect(
    on(
      () => props.target,
      () => setQuery(''),
    ),
  );
  const term = createMemo(() => (props.searchable ? query().trim().toLowerCase() : ''));
  const matches = createMemo(() => {
    if (!term()) return choices();
    const terms = term().split(/\s+/);
    return choices().filter(({ name, provider, id }) => {
      const text = [name, provider, id].join(' ').toLowerCase();
      return terms.every((word) => text.includes(word));
    });
  });
  let port!: HTMLDivElement;
  const selection = () => !props.busy && !term() && props.current;
  createEffect(
    on([() => props.target, selection], ([, model]) => {
      if (!model) return;
      const frame = requestAnimationFrame(() => revealSelection(port));
      onCleanup(() => cancelAnimationFrame(frame));
    }),
  );
  return (
    <>
      <Show when={props.searchable}>
        <PickerSearch
          label="搜索模型或供应商"
          value={query()}
          onChange={setQuery}
          list={() => port}
          chooseFirst={() => {
            const first = matches()[0];
            if (!props.busy && first) props.onChange(first.id);
          }}
        />
      </Show>
      <Show
        when={!props.busy && matches().length}
        fallback={
          <p class={styles.hint} role="status">
            {props.busy ? '子 Agent 执行结束且队列清空后可切换模型' : '没有匹配的模型'}
          </p>
        }
      >
        <div class={styles.list}>
          <Listbox
            as={ScrollArea}
            ref={port}
            class={styles.options}
            aria-label="可用模型"
            options={matches()}
            optionValue="id"
            optionTextValue="name"
            value={props.current ? [props.current] : []}
            selectOnFocus={false}
            disallowEmptySelection
            allowDuplicateSelectionEvents
            shouldSelectOnPressUp
            onChange={([model]) => {
              if (model) props.onChange(model);
            }}
            renderItem={(item) => (
              <Listbox.Item
                item={item}
                class={styles.option}
                // Focusing on press can restore a stale scroll offset before Kobalte handles the click.
                onMouseDown={(event) => {
                  if (event.button === 0) event.preventDefault();
                }}
              >
                <div class={styles.text}>
                  <Listbox.ItemLabel class={styles.name} title={item.rawValue.name}>
                    {item.rawValue.name}
                  </Listbox.ItemLabel>
                  <Show when={item.rawValue.provider}>
                    <Listbox.ItemDescription class={styles.provider} title={item.rawValue.provider}>
                      {item.rawValue.provider}
                    </Listbox.ItemDescription>
                  </Show>
                </div>
                <Listbox.ItemIndicator class={styles.indicator}>
                  <Icon name="check" />
                </Listbox.ItemIndicator>
              </Listbox.Item>
            )}
          />
        </div>
      </Show>
    </>
  );
}

function revealSelection(port: HTMLElement) {
  const selected = port.querySelector('[role="option"][aria-selected="true"]');
  if (!selected) return;
  const row = selected.getBoundingClientRect();
  const box = port.getBoundingClientRect();
  if (row.bottom > box.bottom || row.top < box.top)
    port.scrollTop += row.top - box.top - (box.height - row.height) / 2;
}
