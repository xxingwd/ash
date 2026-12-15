import { Select } from '@kobalte/core/select';
import { createMemo, Show } from 'solid-js';

import type { ModelOption } from '../protocol';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';

export function ModelPicker(props: {
  current?: string;
  options: ModelOption[];
  disabledTitle?: string;
  onOpen?: () => void;
  onChange?: (model: string) => void;
}) {
  const choices = createMemo(() => {
    const options = props.options;
    const current = props.current;
    return !current || options.some((option) => option.id === current)
      ? options
      : [
          { id: current, name: current, provider: current.split('/')[0], current: true, recent: false },
          ...options,
        ];
  });
  const selected = () => choices().find((choice) => choice.id === props.current);
  return (
    <Show when={choices().length}>
      <Select<ModelOption>
        class="model-select"
        options={choices()}
        value={selected()}
        optionValue="id"
        optionTextValue="name"
        allowDuplicateSelectionEvents={false}
        disabled={!!props.disabledTitle || !props.onChange}
        onOpenChange={(open) => {
          if (open) props.onOpen?.();
        }}
        onChange={(choice) => {
          if (choice && choice.id !== props.current) props.onChange?.(choice.id);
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
          aria-label={props.onChange ? '切换模型' : '当前模型'}
          title={props.disabledTitle ?? selected()?.name}
        >
          <Select.Value<ModelOption>>{(value) => value.selectedOption()?.name ?? '选择模型'}</Select.Value>
        </Select.Trigger>
        <Select.Portal>
          <Select.Content class="model-menu">
            <Select.Listbox as={ScrollArea} class="model-options" aria-label="可用模型" />
          </Select.Content>
        </Select.Portal>
      </Select>
    </Show>
  );
}
