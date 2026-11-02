import { createMemo } from 'solid-js';
import type { StepPreview as Preview, StepPhase } from '../protocol';
import { displayToolName } from '../tool-display';

const phases: Record<StepPhase, string> = {
  preparing: '准备中',
  running: '运行中',
  finished: '已完成',
  failed: '失败',
  cancelled: '已取消',
};

/** Overview cards render bounded plain text; full steps belong to the session pane. */
export function StepPreview(props: { preview: Preview }) {
  const text = createMemo(() => {
    const body = props.preview.body;
    switch (body.kind) {
      case 'text':
        return body.text;
      case 'reasoning':
        return `Thinking · ${body.text}`;
      case 'image':
        return body.alt || '图片';
      case 'tool':
        return `${displayToolName(body.name)} · ${phases[body.phase]}`;
      case 'summary':
        return `Compacting · ${phases[body.phase]}`;
    }
  });
  return (
    <p class="agent-step-preview" data-step={props.preview.body.kind}>
      {text()}
    </p>
  );
}
