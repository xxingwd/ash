// Only rich-text HTML uses a DOM patcher. Solid owns the block order and controls.
// Text suffix updates preserve selections in an already rendered prefix.
export function patchMarkdown(node: Node, desired: Node): Node {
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
    const current = node.textContent ?? '',
      next = desired.textContent ?? '';
    if (next.startsWith(current)) {
      if (next.length > current.length) node.append(document.createTextNode(next.slice(current.length)));
      return node;
    }
  }
  patchMarkdownChildren(node, desired);
  return node;
}

export function patchMarkdownChildren(node: Node, desired: Node) {
  const children = [...desired.childNodes];
  children.forEach((child, index) => {
    const previous = node.childNodes[index];
    if (!previous) node.appendChild(child);
    else {
      const next = patchMarkdown(previous, child);
      if (next !== previous) node.replaceChild(next, previous);
    }
  });
  while (node.childNodes.length > children.length) node.lastChild?.remove();
}

// Bound native text shaping runs without changing text or wrapping.
export function splitTextRuns(root: Node) {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  while (walker.nextNode()) nodes.push(walker.currentNode as Text);
  for (const node of nodes) {
    if (node.parentElement?.closest('pre, code') || node.length <= 512) continue;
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
