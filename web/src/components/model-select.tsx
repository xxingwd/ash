import { Select } from '@kobalte/core/select';
import { createMemo, Show } from 'solid-js';
import { actions } from '../actions';
import { header, interactionLocked, ui } from '../store';
import { usePane } from '../session-context';
import { sessionOf, viewOf } from '../pane-target';
import type { ModelOption } from '../protocol';
import { Icon } from './icon';
import { ScrollArea } from './scroll-area';

export function ModelSelect() {
  const pane = usePane();
  const state = createMemo(() => {
    header.version();
    const target = pane.target();
    const local = viewOf(target);
    const view = sessionOf(target);
    const pending = local?.target();
    const creating = pending?.kind === 'creating';
    return {
      models: ui.models,
      current: view?.model ?? (creating ? pending.request.model : (local?.draftModel ?? ui.models?.current)),
      creating,
      disabled:
        creating ||
        interactionLocked(local) ||
        (target.kind !== 'project' && (!view || !!view.active_message_id || !!view.queued)),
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
        allowDuplicateSelectionEvents={false}
        disabled={state().disabled}
        onOpenChange={(open) => {
          if (open) void actions.refreshModels();
        }}
        onChange={(choice) => {
          const view = viewOf(pane.target());
          if (choice && view && choice.id !== state().current)
            void actions.selectModel(choice.id, { paneId: pane.paneId, view });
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
          title={
            state().creating
              ? '确认会话创建结果后可切换模型'
              : state().disabled
                ? '执行结束后可切换模型'
                : selected()?.name
          }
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
