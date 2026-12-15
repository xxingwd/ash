import { createSignal, Show, type Accessor } from 'solid-js';
import { createDetail } from '../session-detail';
import type { bindSession } from '../session-client';
import type { TranscriptRow } from '../session-state';
import type { SessionSummaryItem } from '../session-wire';
import { Spinner } from './icon';
import { Markdown } from './markdown';
import { ProcessDisclosure } from './process-disclosure';
import { ReadError, SummaryError } from './step';

const label = {
  running: '正在压缩上下文…',
  finished: '上下文摘要',
  failed: '上下文压缩失败',
  cancelled: '上下文压缩已取消',
};

export function SummaryDisclosure(props: {
  item: Accessor<SessionSummaryItem>;
  row: TranscriptRow;
  reader: ReturnType<typeof bindSession>['summary'];
  directory?: string;
  expanded?: Set<string>;
}) {
  const [open, setOpen] = createSignal(props.expanded?.has(props.row.id) ?? false);
  function toggle(value: boolean) {
    setOpen(value);
    if (value) props.expanded?.add(props.row.id);
    else props.expanded?.delete(props.row.id);
  }
  const phase = () => props.item().phase;
  const available = () => phase() === 'finished' || phase() === 'failed';
  const detail = createDetail(props.row, props.reader, () => open() && available());
  const text = () => {
    const result = detail.value()?.result;
    return result ? ('text' in result ? result.text : result.error) : props.item().preview;
  };
  return (
    <ProcessDisclosure
      summary
      disabled={!available()}
      label={label[phase()]}
      open={open()}
      onOpenChange={toggle}
    >
      <Show when={detail.loading()}>
        <Spinner />
      </Show>
      <ReadError text={detail.error()} retry={detail.retry} />
      <Show when={phase() !== 'failed'} fallback={<SummaryError text={text()} />}>
        <Markdown text={text()} directory={props.directory} variant="detail" />
      </Show>
    </ProcessDisclosure>
  );
}
