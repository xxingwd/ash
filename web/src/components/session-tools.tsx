import { createSignal, onCleanup, Show } from 'solid-js';
import type { bindSession } from '../session-client';
import type { TranscriptRow } from '../session-state';
import { createCommandPreview, yieldedCommand } from '../command-preview';
import { createDetail } from '../session-detail';
import { displayToolName, toolDescription, toolResourceText } from '../tool-display';
import { editsOf, inspect } from '../inspector';
import { useWorkspace } from '../workspace-context';
import { Spinner } from './icon';
import { ProcessDisclosure, ProcessLabel } from './process-disclosure';
import { ReadError } from './step';
import { ToolResourceAction, ToolSection } from './tool-call';
import { ToolRow } from './tool-row';

type Reader = ReturnType<typeof bindSession>['tool'];
function tool(row: TranscriptRow) {
  const { item } = row.value();
  if (item.kind !== 'tool') throw new Error('Expected Tool');
  return item;
}

export function ToolCall(props: {
  row: TranscriptRow;
  reader: Reader;
  expanded?: Set<string>;
  directory?: string;
}) {
  const workspace = useWorkspace();
  const [inspectionError, setInspectionError] = createSignal('');
  let alive = true;
  onCleanup(() => {
    alive = false;
  });
  const [open, setOpen] = createSignal(props.expanded?.has(props.row.id) ?? false);
  const detail = createDetail(props.row, props.reader, open);
  const item = () => tool(props.row);
  const description = () => toolDescription(item(), props.directory);
  const resource = () => {
    if (!workspace() || props.row.value().kind !== 'committed') return;
    const current = item();
    if (current.phase !== 'finished') return;
    const value = current.resource;
    if (value?.kind === 'url') {
      try {
        const url = new URL(value.url);
        return ['http:', 'https:'].includes(url.protocol) && !url.username && !url.password
          ? value
          : undefined;
      } catch {
        return;
      }
    }
    if (props.directory) return value ?? undefined;
  };
  async function activate(event: MouseEvent) {
    if (event.button || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    const value = resource();
    const target = workspace();
    if (!value || !target) return;
    event.preventDefault();
    if (value.kind === 'url') return inspect(target, { kind: 'url', url: value.url });
    const directory = props.directory;
    if (!directory) return;
    if (value.kind === 'file')
      return inspect(target, { kind: 'file', directory, path: value.path, line: value.line ?? undefined });
    const epoch = props.reader.epoch();
    if (epoch === undefined) return;
    const signal = target.beginInspection();
    const current = () =>
      alive &&
      !signal.aborted &&
      workspace() === target &&
      props.reader.epoch() === epoch &&
      resource() === value;
    try {
      setInspectionError('');
      const data = detail.value() ?? (await props.reader.read(props.row, epoch, true));
      if (!current()) return;
      if (!data) throw new Error('工具详情不可用');
      const args = data.input;
      const edits = editsOf(
        args && typeof args === 'object' && !Array.isArray(args) ? args.edits : undefined,
      );
      inspect(target, { kind: 'edit', directory, path: value.path, edits });
    } catch (failure) {
      if (current()) setInspectionError(failure instanceof Error ? failure.message : String(failure));
    }
  }
  const input = () => detail.value()?.input;
  const output = () => {
    const result = detail.value()?.result;
    switch (result?.kind) {
      case 'output':
        return result.text;
      case 'error':
        return result.message;
      case 'unknown':
        return '工具结果未知';
    }
  };
  const preview = createCommandPreview(() => {
    if (!open() || props.reader.epoch() === undefined) return;
    const current = item();
    if (current.name !== 'exec_command' && current.name !== 'write_stdin') return;
    const active = current.phase === 'running';
    if (!active && (current.phase !== 'finished' || !yieldedCommand(output()))) return;
    return { session: props.reader.sessionId, item: props.row.id, active };
  });
  return (
    <div data-item={props.row.id}>
      <ProcessDisclosure
        open={open()}
        onOpenChange={(value) => {
          setOpen(value);
          if (value) props.expanded?.add(props.row.id);
          else props.expanded?.delete(props.row.id);
        }}
        label={displayToolName(item().name)}
        ariaLabel={resource() ? undefined : `${displayToolName(item().name)} ${description()}`.trim()}
        header={(trigger) => (
          <ToolRow
            name={trigger}
            description={resource() ? undefined : description()}
            active={item().phase === 'running' || item().phase === 'preparing'}
          >
            <Show when={resource()}>
              {(value) => (
                <ToolResourceAction
                  resource={value()}
                  directory={props.directory}
                  label={
                    value().kind === 'edit' && description()
                      ? description()
                      : toolResourceText(value(), props.directory)
                  }
                  activate={activate}
                />
              )}
            </Show>
          </ToolRow>
        )}
      >
        <Show when={item().parent_tool_id}>
          {(id) => (
            <Show when={props.reader.parent(id())} fallback={<ProcessLabel>父调用尚未加载</ProcessLabel>}>
              {(parent) => (
                <ToolRow name={`来自 ${displayToolName(parent().name)}`} description={parent().preview} />
              )}
            </Show>
          )}
        </Show>
        <Show when={detail.loading()}>
          <Spinner />
        </Show>
        <ReadError text={detail.error()} retry={detail.retry} />
        <Show when={input() !== undefined}>
          <ToolSection kind="input" text={JSON.stringify(input(), null, 2)} />
        </Show>
        <ReadError text={preview.error()} retry={preview.retry} />
        <Show when={preview.text()}>{(text) => <ToolSection kind="output" text={text()} />}</Show>
        <Show when={output() !== undefined && !preview.text()}>
          <ToolSection kind="output" text={output()!} />
        </Show>
      </ProcessDisclosure>
      <Show when={inspectionError()}>
        <span class="read-error" role="alert">
          {inspectionError()}
        </span>
      </Show>
    </div>
  );
}
