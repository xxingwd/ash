import {
  createComputed,
  createMemo,
  createRenderEffect,
  createSignal,
  For,
  Index,
  onCleanup,
  untrack,
} from 'solid-js';
import { inspect } from '../inspector';
import { createMarkdownStream, type MarkdownBlock } from '../markdown-stream';
import { useWorkspace } from '../workspace-context';
import { MarkdownCode } from './markdown-code';
import { patchMarkdown, splitTextRuns } from './markdown-dom';
import { createMarkdownTyping, stageMarkdownTail } from './markdown-typing';
import { createImagePreview } from './image-preview';
import styles from './markdown.module.css';

/** Rich blocks have no extra layout wrapper: their semantic nodes stay direct
 * children of .markdown. Only changed HTML is patched, never the stable prefix.
 */
function RichBlock(props: {
  block: MarkdownBlock;
  typing: () => ReturnType<typeof createMarkdownTyping> | undefined;
}) {
  let roots: Node[] = [],
    revision = 0;
  const [patched, setPatched] = createSignal(0);
  const [nodes, setNodes] = createSignal<Node[]>([]);
  const [codes, setCodes] = createSignal<HTMLElement[]>([]);
  const html = createMemo(() => props.block.html);
  createRenderEffect(() => {
    const template = document.createElement('template');
    template.innerHTML = html();
    splitTextRuns(template.content, styles.chunk);
    const typing = untrack(props.typing);
    const bindTail = typing && stageMarkdownTail(template.content, roots);
    roots = [...template.content.childNodes].map((node, index) =>
      roots[index] ? patchMarkdown(roots[index], node) : node,
    );
    typing?.start(bindTail?.(roots) ?? []);
    setNodes(roots);
    setCodes(
      roots.flatMap((node) =>
        node instanceof Element ? [...node.querySelectorAll<HTMLElement>('code[data-language]')] : [],
      ),
    );
    // Publish after patching: an HTML memo can update before DOM-backed code
    // sources do, so controls must not observe that earlier notification.
    setPatched(++revision);
  });
  return (
    <>
      {nodes()}
      <For each={codes()}>
        {(code) => <MarkdownCode code={code} revision={patched()} streaming={props.block.streaming} />}
      </For>
    </>
  );
}

export function Markdown(props: {
  text: string;
  streaming?: boolean;
  directory?: string;
  variant?: 'detail';
}) {
  const workspace = useWorkspace();
  const preview = createImagePreview();
  const stream = createMarkdownStream();
  const typing = createMarkdownTyping();
  const [blocks, setBlocks] = createSignal<readonly MarkdownBlock[]>([]);
  let previous: string | undefined;
  let typingIndex = -1;
  createComputed(() => {
    const { text, streaming } = props;
    const next = stream.update(text, streaming);
    const index = next.length - 1;
    const animate = streaming && previous !== undefined && text.startsWith(previous) && typing.enabled();
    // A pending tail must be readable before a new final block takes over.
    if (!animate || index !== typingIndex) typing.finish();
    typingIndex = animate ? index : -1;
    previous = text;
    setBlocks(next);
  });
  onCleanup(typing.cancel);
  return (
    <div
      class={`markdown-host ${preview.class}`}
      classList={{ [styles.detail]: props.variant === 'detail' }}
      onKeyDown={preview.onKeyDown}
      onClick={(event) => {
        if (preview.onClick(event)) return;
        if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || event.button !== 0) return;
        const element = (event.target as Element).closest('a');
        if (
          element instanceof HTMLAnchorElement &&
          /^https?:\/\//i.test(element.getAttribute('href') ?? '')
        ) {
          if (inspect(workspace(), { kind: 'url', url: element.href })) event.preventDefault();
        } else if (props.directory && element && !element.closest('pre')) {
          const path = element.getAttribute('data-resource-path');
          if (path) {
            event.preventDefault();
            inspect(workspace(), {
              kind: 'file',
              directory: props.directory,
              path,
              line: Number(element.getAttribute('data-resource-line')) || undefined,
            });
          }
        }
      }}
    >
      <div class="prose markdown">
        {/* Source slots are append-ordered, not reorderable business entities.
            Keep their owners through token type changes and stream completion. */}
        <Index each={blocks()}>
          {(block, index) => (
            <RichBlock block={block()} typing={() => (index === typingIndex ? typing : undefined)} />
          )}
        </Index>
      </div>
    </div>
  );
}
