import type { Token, TokensList } from 'marked';
import { markdownHtml, markdownTokens, repairMarkdown } from './format';

export type MarkdownBlock = {
  readonly html: string;
  readonly streaming: boolean;
};

// Lists/quotes remain whole Marked tokens. Blank lines alone do not seal a list,
// and a provisional table or setext heading can change the preceding paragraph.
// Retain two content tokens and only cut at a verbatim blank-line boundary.
function stableBoundary(source: string, tokens: TokensList): number {
  if (tokens.map((token) => token.raw).join('') !== source) return 0;
  const content = tokens.filter((token) => token.type !== 'space');
  const retained = content.at(-2) ?? content[0];
  let offset = 0,
    boundary = 0;
  for (const token of tokens) {
    if (token === retained) break;
    offset += token.raw.length;
    if (source.slice(offset - 2, offset) === '\n\n') boundary = offset;
  }
  return boundary;
}

/** Per Markdown instance: immutable prefix + active tail, without a second grammar.
 * Reference definitions are document-global, including definitions inside lists.
 * Once one appears, use full-document lexing so earlier references resolve at once.
 */
export function createMarkdownStream() {
  let previous = '';
  let offset = 0;
  let frozen: MarkdownBlock[] = [];
  let referenceDocument = false;

  function render(tokens: Token[], streaming: boolean): MarkdownBlock[] {
    return tokens
      .filter((token) => token.type !== 'space' && token.type !== 'def')
      .map((token) => ({ streaming, html: markdownHtml([token]) }));
  }

  return {
    update(text: string, streaming = false): readonly MarkdownBlock[] {
      // Match Marked's newline normalization, including a CRLF split across updates.
      const source = text.replace(/\r\n?/g, '\n');
      if (!streaming) {
        previous = source;
        offset = 0;
        frozen = [];
        referenceDocument = false;
        return render(markdownTokens(source), false);
      }
      const displaySource = repairMarkdown(text).replace(/\r\n?/g, '\n');
      // Repair can change an earlier unmatched bracket across blank lines.
      // Retain its whole-document semantics rather than repairing slices independently.
      if (!source.startsWith(previous) || displaySource.slice(0, offset) !== source.slice(0, offset)) {
        offset = 0;
        frozen = [];
        referenceDocument = false;
      }
      previous = source;
      const tail = source.slice(offset);
      const tokens = markdownTokens(tail);
      if (Object.keys(tokens.links).length) referenceDocument = true;
      if (referenceDocument) {
        offset = 0;
        frozen = [];
      }
      if (!referenceDocument) {
        const boundary = stableBoundary(tail, tokens);
        if (boundary && displaySource.startsWith(source.slice(0, offset + boundary))) {
          const prefix = markdownTokens(tail.slice(0, boundary));
          frozen = [...frozen, ...render(prefix, false)];
          offset += boundary;
        }
      }
      const display = markdownTokens(displaySource.slice(offset));
      return [...frozen, ...render(display, streaming)];
    },
  };
}
