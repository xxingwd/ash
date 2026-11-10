import { useWorkspace } from '../workspace-context';
import { Portal } from 'solid-js/web';
import { IconButton } from './icon-button';
import { actions } from '../actions';
import { createRenderEffect, createSignal, For, onCleanup } from 'solid-js';
import { markdown } from '../format';
import type { CodeHighlighter } from '../highlight';
import { inspect } from '../inspector';
import { Icon } from './icon';
import { Mermaid } from './mermaid';

// Only rich-text HTML needs a DOM patcher. Solid owns the shell, messages and controls.
// Appending text suffixes preserves a selection in an already rendered prefix.
function patch(node: Node, desired: Node): Node {
  if (node.nodeName !== desired.nodeName) {
    node.parentNode?.replaceChild(desired, node);
    return desired;
  }
  if (node instanceof Text && desired instanceof Text) {
    const current = node.data,
      next = desired.data;
    if (current === next) return node;
    let prefix = 0;
    while (prefix < current.length && prefix < next.length && current[prefix] === next[prefix]) prefix++;
    if (prefix < current.length) node.deleteData(prefix, current.length - prefix);
    node.appendData(next.slice(prefix));
    return node;
  }
  if (!(node instanceof Element) || !(desired instanceof Element)) return node;
  for (const attribute of [...node.attributes])
    if (!desired.hasAttribute(attribute.name)) node.removeAttribute(attribute.name);
  for (const attribute of desired.attributes)
    if (node.getAttribute(attribute.name) !== attribute.value)
      node.setAttribute(attribute.name, attribute.value);
  if (node.hasAttribute('data-code-actions') || node.hasAttribute('data-mermaid-preview')) return node;
  const children = [...desired.childNodes];
  children.forEach((child, index) => {
    if (node.childNodes[index]) patch(node.childNodes[index], child);
    else node.append(child);
  });
  while (node.childNodes.length > children.length) node.lastChild?.remove();
  return node;
}

// Chromium lays out very long unbroken text runs quadratically. Adjacent text nodes
// keep the exact text and wrapping while bounding each native shaping run.
function splitTextRuns(root: Element) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  while (walker.nextNode()) nodes.push(walker.currentNode as Text);
  for (const node of nodes) {
    if (node.parentElement?.closest('pre, code')) continue;
    if (node.length <= 512) continue;
    const source = node.data,
      fragment = document.createDocumentFragment();
    for (let offset = 0; offset < source.length;) {
      const end = source.charCodeAt(offset + 511);
      const length = end >= 0xd800 && end <= 0xdbff ? 513 : 512;
      fragment.append(document.createTextNode(source.slice(offset, offset + length)));
      offset += length;
    }
    node.replaceWith(fragment);
  }
}
export function Markdown(props: { text: string; streaming?: boolean; directory?: string }) {
  const workspace = useWorkspace();
  let host!: HTMLDivElement;
  const [toolbars, setToolbars] = createSignal<HTMLElement[]>([]);
  const [diagrams, setDiagrams] = createSignal<HTMLElement[]>([]);
  const view = (
    <div
      class="markdown-host"
      ref={host}
      onClick={(event) => {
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
    />
  );
  let generation = 0,
    disposed = false;
  const highlighted = new WeakMap<HTMLElement, { source: string; html: string }>();
  const highlighters = new WeakMap<HTMLElement, Promise<CodeHighlighter>>();
  createRenderEffect(() => {
    const html = markdown(props.text, props.streaming),
      current = ++generation;
    const template = document.createElement('template');
    template.innerHTML = html;
    const next = template.content.firstElementChild!;
    splitTextRuns(next);
    const highlightedCode = 'code[data-language]:not([data-language="mermaid"])';
    const previous = [...host.querySelectorAll<HTMLElement>(highlightedCode)];
    [...next.querySelectorAll<HTMLElement>(highlightedCode)].forEach((code, index) => {
      const cached = highlighted.get(previous[index]);
      if (cached?.source === code.textContent && code.dataset.language === previous[index]?.dataset.language)
        code.innerHTML = cached.html;
    });
    if (host.firstElementChild) patch(host.firstElementChild, next);
    else host.append(next);
    setToolbars([...host.querySelectorAll<HTMLElement>('[data-code-actions]')]);
    setDiagrams([...host.querySelectorAll<HTMLElement>('[data-mermaid-preview]')]);
    if (!host.querySelector(highlightedCode)) return;
    // A local Vite chunk contains the highlighter, selected grammars and both themes.
    import('../highlight')
      .then(async ({ createCodeHighlighter }) => {
        if (disposed || generation !== current) return;
        for (const code of host.querySelectorAll<HTMLElement>(highlightedCode)) {
          const source = code.textContent ?? '';
          if (highlighted.get(code)?.source === source) continue;
          if (!highlighters.has(code))
            highlighters.set(code, createCodeHighlighter(code.dataset.language ?? 'text'));
          const render = await highlighters.get(code)!;
          const result = await render(source);
          if (disposed || generation !== current || !code.isConnected) return;
          const template = document.createElement('template');
          template.innerHTML = result;
          const desired = code.cloneNode(false) as HTMLElement;
          desired.append(template.content);
          patch(code, desired);
          highlighted.set(code, { source, html: result });
        }
      })
      .catch(() => {
        /* Unknown languages or unavailable chunks remain readable plain code. */
      });
  });
  onCleanup(() => {
    disposed = true;
    generation++;
  });
  return (
    <>
      {view}
      <For each={toolbars()}>
        {(toolbar) => (
          <Portal mount={toolbar}>
            <IconButton
              class="copy-button"
              data-copy-code
              aria-label="复制代码"
              tooltip="复制代码"
              onClick={() =>
                actions.copyText(toolbar.closest('.code-card')?.querySelector('code')?.textContent ?? '')
              }
            >
              <Icon name="copy" />
            </IconButton>
          </Portal>
        )}
      </For>
      <For each={diagrams()}>
        {(mount) => (
          <Mermaid
            mount={mount}
            toolbar={mount.closest('.code-card')!.querySelector<HTMLElement>('[data-code-actions]')!}
            source={(diagrams(), mount.closest('.code-card')?.querySelector('code')?.textContent ?? '')}
            streaming={props.streaming}
          />
        )}
      </For>
    </>
  );
}
