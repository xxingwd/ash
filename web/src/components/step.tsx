import { createMemo, Show, type JSX } from 'solid-js';
import type { Part, PartBody } from '../protocol';
import { readGroups, toolOf } from '../tool-display';
import { revealExpansion } from '../reading';
import { Markdown } from './markdown';
import { ToolDetail } from './tool-call';

type StepKind = 'input' | 'text' | 'thought' | 'tool' | 'summary';

export function Step(props: {
  kind: StepKind;
  children: JSX.Element;
  actions?: JSX.Element;
  user?: boolean;
}) {
  return (
    <div class="conversation-step" classList={{ 'user-step': props.user }} data-step={props.kind}>
      <div class="step-content">{props.children}</div>
      <Show when={props.actions}>
        <div class="step-actions">{props.actions}</div>
      </Show>
    </div>
  );
}
export function InputPart(props: { part: Part }) {
  if (props.part.body.kind === 'image') {
    const body = () => props.part.body as Extract<PartBody, { kind: 'image' }>;
    return (
      <img
        alt={body().alt ?? '输入图片'}
        loading="lazy"
        src={`data:${body().media_type};base64,${body().data}`}
      />
    );
  }
  const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
  return <div class="prose">{text()}</div>;
}
function stepKind(part: Part): StepKind {
  switch (part.body.kind) {
    case 'reasoning':
      return 'thought';
    case 'tool':
      return 'tool';
    case 'summary':
      return 'summary';
    default:
      return 'text';
  }
}
export function PartStep(props: {
  part?: Part;
  streaming: boolean;
  directory?: string;
  expanded?: Set<string>;
  reads?: ReturnType<typeof readGroups>;
}) {
  const expanded = new Set<string>();
  const visible = () => {
    const part = props.part;
    if (!part) return;
    const absorbed =
      part.body.kind === 'tool' &&
      part.body.name === 'read' &&
      part.body.progress.kind === 'finished' &&
      !(props.reads?.get(part.id)?.length ?? 1);
    return absorbed ? undefined : part;
  };
  return (
    <Show when={visible()?.id} keyed>
      {(_id) => (
        <Step kind={stepKind(visible()!)}>
          <PartContent
            part={visible()!}
            streaming={props.streaming}
            reads={props.reads}
            directory={props.directory}
            expanded={props.expanded ?? expanded}
          />
        </Step>
      )}
    </Show>
  );
}
function PartContent(props: {
  part: Part;
  streaming: boolean;
  directory?: string;
  expanded: Set<string>;
  reads?: ReturnType<typeof readGroups>;
}) {
  switch (props.part.body.kind) {
    case 'text': {
      const text = () => (props.part.body.kind === 'text' ? props.part.body.text : '');
      return (
        <Show when={text()}>
          <div data-part={props.part.id}>
            <Markdown text={text()} streaming={props.streaming} directory={props.directory} />
          </div>
        </Show>
      );
    }
    case 'reasoning': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'reasoning' }>;
      return (
        <Show when={body().text}>
          <details
            class="thought-block"
            data-part={props.part.id}
            open={props.expanded.has(props.part.id)}
            onToggle={(event) => {
              if (event.currentTarget.open) props.expanded.add(props.part.id);
              else props.expanded.delete(props.part.id);
              revealExpansion(event.currentTarget);
            }}
          >
            <summary class="disclosure-trigger">Thinking · {body().elapsed_seconds}s</summary>
            <div class="disclosure-content">
              <Markdown text={body().text} streaming={props.streaming} />
            </div>
          </details>
        </Show>
      );
    }
    case 'tool': {
      const body = () => props.part.body as Extract<PartBody, { kind: 'tool' }>;
      const tool = createMemo(() => toolOf(props.part)!);
      const finished = () => body().progress.kind === 'finished';
      return (
        <div data-part={props.part.id}>
          <ToolDetail
            tool={tool()}
            calls={finished() ? (props.reads?.get(props.part.id) ?? [tool()]) : undefined}
            directory={props.directory}
            running={!finished()}
            open={props.expanded.has(props.part.id)}
            onOpenChange={(open) => {
              if (open) props.expanded.add(props.part.id);
              else props.expanded.delete(props.part.id);
            }}
          />
        </div>
      );
    }
    case 'summary': {
      const text = () => (props.part.body.kind === 'summary' ? props.part.body.text : '');
      return (
        <details
          class="summary-card"
          data-part={props.part.id}
          open={props.expanded.has(props.part.id)}
          onToggle={(event) => {
            if (event.currentTarget.open) props.expanded.add(props.part.id);
            else props.expanded.delete(props.part.id);
            revealExpansion(event.currentTarget);
          }}
        >
          <summary class="disclosure-trigger">上下文摘要</summary>
          <Markdown text={text()} />
        </details>
      );
    }
    case 'image':
      return <InputPart part={props.part} />;
  }
}
