const graphemes = new Intl.Segmenter();
const prose = /^(P|LI|OL|UL|BLOCKQUOTE|STRONG|EM|DEL)$/;

type TextRun = { node: Text; suffix: string };

/** Prepare only the last prose text run. Links, code and other structures are
 * installed by the normal patcher, never reconstructed by the animation.
 */
export function stageMarkdownTail(fragment: DocumentFragment, roots: readonly Node[]) {
  let desired = fragment.lastElementChild;
  if (!desired) return;
  const root = Array.from(fragment.childNodes).indexOf(desired);
  let current: Node | undefined = roots[root];
  const path: number[] = [];
  for (;;) {
    if (!prose.test(desired.tagName) || (current && current.nodeName !== desired.nodeName)) return;
    const children: ChildNode[] = Array.from(desired.childNodes);
    const last = children.findLastIndex((node) => !(node instanceof Text && !node.data.trim()));
    const child = children[last];
    if (child instanceof Element) {
      path.push(last);
      current = current?.childNodes[last];
      desired = child;
      continue;
    }
    if (!(child instanceof Text)) return;
    // Adjacent Text nodes can be one run split for browser text shaping.
    let start = last;
    while (children[start - 1] instanceof Text) start--;
    const texts = children.slice(start, last + 1) as Text[];
    const target = texts.map((node) => node.data).join('');
    let visible = '';
    for (let index = start; current?.childNodes[index] instanceof Text; index++) {
      visible += (current.childNodes[index] as Text).data;
    }
    if (target.length <= visible.length || !target.startsWith(visible)) return;
    let offset = visible.length;
    const suffixes = texts.map((node) => {
      const suffix = node.data.slice(Math.max(0, offset));
      offset -= node.length;
      if (suffix) node.deleteData(node.length - suffix.length, suffix.length);
      return suffix;
    });
    // The patcher may reuse the old Text nodes or install these new ones.
    return (patched: readonly Node[]): TextRun[] => {
      const parent = path.reduce((node, index) => node.childNodes[index], patched[root]);
      return suffixes.flatMap((suffix, index) =>
        suffix ? [{ node: parent.childNodes[start + index] as Text, suffix }] : [],
      );
    };
  }
}

export function createMarkdownTyping() {
  let frame: number | undefined;
  let motion: MediaQueryList | undefined;
  let runs: TextRun[] = [];
  let remaining = '';
  let run = 0;
  let offset = 0;
  const enabled = () => !(motion ??= window.matchMedia('(prefers-reduced-motion: reduce)')).matches;

  function append(length: number) {
    while (length > 0) {
      const { node, suffix } = runs[run];
      const end = Math.min(suffix.length, offset + length);
      node.appendData(suffix.slice(offset, end));
      length -= end - offset;
      offset = end;
      if (offset === suffix.length) {
        run++;
        offset = 0;
      }
    }
  }

  function cancel() {
    if (frame !== undefined) cancelAnimationFrame(frame);
    frame = undefined;
    runs = [];
    remaining = '';
    run = offset = 0;
  }

  function reveal() {
    frame = undefined;
    let length = remaining.length;
    if (enabled()) {
      // One grapheme per frame for small updates; catch up faster on large bursts.
      const { index, segment } = graphemes.segment(remaining).containing(Math.ceil(length / 12) - 1)!;
      length = index + segment.length;
    }
    append(length);
    remaining = remaining.slice(length);
    if (remaining) frame = requestAnimationFrame(reveal);
    else cancel();
  }

  return {
    enabled,
    cancel,
    finish() {
      append(remaining.length);
      cancel();
    },
    start(next: TextRun[]) {
      cancel();
      runs = next;
      remaining = next.map(({ suffix }) => suffix).join('');
      if (remaining) frame = requestAnimationFrame(reveal);
    },
  };
}
