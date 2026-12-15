type CodeSource = { text: string; generation: number };
const codeSources = new WeakMap<Element, CodeSource>();

export function readMarkdownCode(code: Element): CodeSource {
  let source = codeSources.get(code);
  if (!source) {
    source = { text: code.textContent ?? '', generation: 0 };
    codeSources.set(code, source);
  }
  return source;
}

// Only rich-text HTML uses a DOM patcher. Solid owns the block order and controls.
// Text suffix updates preserve selections in an already rendered prefix.
export function patchMarkdown<T extends Node>(node: T, desired: T): T {
  if (node.nodeName !== desired.nodeName) return desired;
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
  if (
    node.matches('.code-card') &&
    node.querySelector('code')?.getAttribute('data-language') !==
      desired.querySelector('code')?.getAttribute('data-language')
  )
    return desired;
  // Removing attributes mutates this live collection, so iterate over a snapshot.
  // oxlint-disable-next-line unicorn/no-useless-spread
  for (const attribute of [...node.attributes])
    if (!desired.hasAttribute(attribute.name)) node.removeAttribute(attribute.name);
  for (const attribute of desired.attributes)
    if (node.getAttribute(attribute.name) !== attribute.value)
      node.setAttribute(attribute.name, attribute.value);
  if (node.hasAttribute('data-code-actions') || node.hasAttribute('data-mermaid-preview')) return node;
  // The code component owns highlighted spans. Keep its existing prefix while
  // exposing new source immediately; the tokenizer later colors only new work.
  if (node.matches('code[data-language]')) {
    const current = readMarkdownCode(node);
    const text = desired.textContent ?? '';
    if (text === current.text) return node;
    const append = text.startsWith(current.text);
    // A retry can replace the DOM irreversibly even if the text later grows
    // back to the original value before the async highlighter runs again.
    codeSources.set(node, { text, generation: current.generation + (append ? 0 : 1) });
    if (append) {
      node.append(document.createTextNode(text.slice(current.text.length)));
      return node;
    }
  }
  patchMarkdownChildren(node, desired);
  return node;
}

export function patchMarkdownPrefix(node: Node, desired: Node, after: ChildNode | null = null) {
  for (let child = desired.firstChild; child;) {
    // Appending or replacing can move this child out of the desired fragment.
    const next = child.nextSibling;
    const previous = after ? after.nextSibling : node.firstChild;
    if (!previous) after = node.appendChild(child);
    else {
      after = patchMarkdown(previous, child);
      if (after !== previous) node.replaceChild(after, previous);
    }
    child = next;
  }
  return after;
}

export function patchMarkdownChildren(node: Node, desired: Node, after: ChildNode | null = null) {
  const last = patchMarkdownPrefix(node, desired, after);
  while (node.lastChild && node.lastChild !== last) node.lastChild.remove();
}

// Let the browser defer offscreen layout in exceptionally long plain paragraphs.
// Keep every text node in the DOM for selection, find and copy.
const chunkSize = 8192;
const graphemes = new Intl.Segmenter();

export function splitTextRuns(root: Node, chunkClass: string) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  while (walker.nextNode()) nodes.push(walker.currentNode as Text);
  for (const node of nodes) {
    if (node.parentElement?.closest('pre, code') || node.length <= 512) continue;
    const source = node.data,
      fragment = document.createDocumentFragment();
    const paragraph = node.parentElement;
    const chunked =
      source.length > chunkSize * 2 && paragraph?.tagName === 'P' && paragraph.childNodes.length === 1;
    if (chunked) {
      const segments = graphemes.segment(source);
      for (let offset = 0; offset < source.length;) {
        const end = segments.containing(Math.min(offset + chunkSize, source.length) - 1)!;
        const next = end.index + end.segment.length;
        // Keep the first text runs in place when a preview expands or a stream grows.
        const target = offset === 0 ? fragment : fragment.appendChild(document.createElement('span'));
        if (target instanceof HTMLSpanElement) target.className = chunkClass;
        appendTextRuns(target, source.slice(offset, next));
        offset = next;
      }
    } else appendTextRuns(fragment, source);
    node.replaceWith(fragment);
  }
}

function appendTextRuns(parent: Node, source: string) {
  for (let offset = 0; offset < source.length;) {
    const end = source.charCodeAt(offset + 511);
    const length = end >= 0xd800 && end <= 0xdbff ? 513 : 512;
    parent.appendChild(document.createTextNode(source.slice(offset, offset + length)));
    offset += length;
  }
}
