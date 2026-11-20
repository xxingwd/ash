import { createMemo, createRenderEffect, createSignal, For, Index } from 'solid-js';
import { inspect } from '../inspector';
import { createMarkdownStream, type MarkdownBlock } from '../markdown-stream';
import { useWorkspace } from '../workspace-context';
import { MarkdownCode } from './markdown-code';
import { patchMarkdown, splitTextRuns } from './markdown-dom';
import { createImagePreview } from './image-preview';
import styles from './markdown.module.css';

/** Rich blocks have no extra layout wrapper: their semantic nodes stay direct
 * children of .markdown. Only changed HTML is patched, never the stable prefix.
 */
function RichBlock(props: { block: MarkdownBlock }) {
  let roots: Node[] = [],
    revision = 0;
  const [patched, setPatched] = createSignal(0);
  const [nodes, setNodes] = createSignal<Node[]>([]);
  const [codes, setCodes] = createSignal<HTMLElement[]>([]);
  const html = createMemo(() => props.block.html);
  createRenderEffect(() => {
    const template = document.createElement('template');
    template.innerHTML = html();
    splitTextRuns(template.content);
    roots = [...template.content.childNodes].map((node, index) =>
      roots[index] ? patchMarkdown(roots[index], node) : node,
    );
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
  const blocks = createMemo(() => stream.update(props.text, props.streaming));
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
          event.preventDefault();
          inspect(workspace(), { kind: 'url', url: element.href });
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
        <Index each={blocks()}>{(block) => <RichBlock block={block()} />}</Index>
      </div>
    </div>
  );
}
