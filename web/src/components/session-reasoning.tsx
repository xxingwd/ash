import { createSignal, Show, type Accessor } from 'solid-js';
import type { bindSession } from '../session-client';
import type { TranscriptRow } from '../session-state';
import type { SessionReasoning } from '../session-wire';
import { createDetail } from '../session-detail';
import { formatDuration } from '../format';
import { Spinner } from './icon';
import { Markdown } from './markdown';
import { ProcessDisclosure } from './process-disclosure';
import { ReadError } from './step';

export function ReasoningDisclosure(props: {
  item: Accessor<SessionReasoning>;
  row: TranscriptRow;
  reader: ReturnType<typeof bindSession>['reasoning'];
  directory?: string;
  expanded?: Set<string>;
}) {
  const [open, setOpen] = createSignal(props.expanded?.has(props.row.id) ?? false);
  function toggle(value: boolean) {
    setOpen(value);
    if (value) props.expanded?.add(props.row.id);
    else props.expanded?.delete(props.row.id);
  }
  const detail = createDetail(props.row, props.reader, open);
  const label = () => {
    const seconds = props.item().elapsed_seconds;
    return `Thinking${seconds ? ` · ${formatDuration(seconds * 1000)}` : ''}`;
  };
  return (
    <ProcessDisclosure label={label()} open={open()} onOpenChange={toggle}>
      <Show when={detail.loading()}>
        <Spinner />
      </Show>
      <ReadError text={detail.error()} retry={detail.retry} />
      <Markdown
        text={detail.value()?.text ?? props.item().preview}
        directory={props.directory}
        variant="detail"
      />
    </ProcessDisclosure>
  );
}
