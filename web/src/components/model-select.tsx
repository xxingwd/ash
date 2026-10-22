import { Select } from '@kobalte/core/select';
import { createMemo, Show } from 'solid-js';
import { actions } from '../actions';
import { header, ui } from '../store';
import type { ModelOption } from '../protocol';
import { Icon, Spinner } from './icon';

export function ModelSelect() {
  const state = createMemo(() => {
    header.version();
    return {
      models: ui.models,
      current: ui.view?.model ?? ui.models?.current,
      busy: ui.local.modelBusy,
      disabled:
        ui.local.modelBusy ||
        ui.local.sending ||
        (!ui.draft && (!ui.view || !!ui.view.active_message_id || !!ui.view.queued)),
    };
  });
  const choices = () => {
    const options = state().models?.choices ?? [];
    const current = state().current;
    return !current || options.some((option) => option.id === current)
      ? options
      : [
          { id: current, name: current, provider: current.split('/')[0], current: true, recent: false },
          ...options,
        ];
  };
  const selected = () => choices().find((choice) => choice.id === state().current);
  return (
    <Show when={choices().length}>
      <Select<ModelOption>
        class="model-select"
        options={choices()}
        value={selected()}
        optionValue="id"
        optionTextValue="name"
        disabled={state().disabled}
        onChange={(choice) => {
          if (choice && choice.id !== state().current) actions.selectModel(choice.id);
        }}
        placement="top-start"
        gutter={8}
        itemComponent={(props) => (
          <Select.Item item={props.item} class="model-option">
            <div class="model-option-text">
              <Select.ItemLabel class="model-option-name" title={props.item.rawValue.name}>
                {props.item.rawValue.name}
              </Select.ItemLabel>
              <Select.ItemDescription class="model-option-provider" title={props.item.rawValue.provider}>
                {props.item.rawValue.provider}
              </Select.ItemDescription>
            </div>
            <Select.ItemIndicator class="model-option-indicator">
              <Icon name="check" />
            </Select.ItemIndicator>
          </Select.Item>
        )}
      >
        <Select.Trigger
          class="model-trigger"
          aria-label="切换模型"
          title={state().disabled ? '执行结束后可切换模型' : selected()?.name}
        >
          <Select.Value<ModelOption>>{(value) => value.selectedOption()?.name ?? '选择模型'}</Select.Value>
          <Show when={state().busy}>
            <Spinner />
          </Show>
        </Select.Trigger>
        <Select.Portal>
          <Select.Content class="model-menu">
            <Select.Listbox aria-label="可用模型" />
          </Select.Content>
        </Select.Portal>
      </Select>
    </Show>
  );
}
