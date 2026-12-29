import { fileReference } from './resource-target';
import {
  Marked,
  Parser,
  Renderer,
  Tokenizer,
  type RendererThis,
  type Token,
  type Tokens,
  type TokenizerThis,
} from 'marked';
import remend from 'remend';
import DOMPurify from 'dompurify';

export const escapeHtml = (value: unknown) =>
  // String coercion is intentional: escaping accepts arbitrary display values.
  // oxlint-disable-next-line typescript/no-base-to-string
  String(value ?? '').replace(
    /[&<>"']/g,
    (character) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[character]!,
  );

// Marked emits HTML strings, not Solid components. This trusted SVG uses the
// Lucide Check geometry (ISC), matching CheckField without mounting UI in parsing.
const checkSvg =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="M20 6 9 17l-5-5"></path></svg>';

function fileLink(label: string, path: string, line?: number) {
  return `<a href="#" data-resource-path="${escapeHtml(path)}"${line ? ` data-resource-line="${line}"` : ''} title="在侧栏查看 ${escapeHtml(path)}${line ? `:${line}` : ''}">${label}</a>`;
}

function webLink(label: string, url: string) {
  return `<a href="${escapeHtml(url)}" target="_blank" rel="noopener noreferrer" title="在侧栏预览网页">${label}</a>`;
}

function linkFiles(html: string) {
  // Match complete components first, including Han characters. Keep adjacent prose
  // outside references such as 查看src/main.rs or docs/说明.md中的示例.
  return html.replace(
    /(?<![\w\p{Script=Han}./\\:@%+-])(?:\.{1,2}[/\\]|[/\\])?[\w.\p{Script=Han}-]+(?:[/\\][\w.\p{Script=Han}-]+)*(?::\d+(?::\d+)?)?(?![\w/\\:])/gu,
    (candidate) => {
      if (!/[./\\]/.test(candidate)) return candidate;
      const prefix = candidate.match(/^\p{Script=Han}+(?=[a-z_][\w.-]*[/\\])/iu)?.[0] ?? '';
      const rest = candidate.slice(prefix.length);
      const text = rest.replace(/\.+$/, '').replace(/(\.[a-z]+)\p{Script=Han}+$/iu, '$1');
      const reference = fileReference(text);
      if (
        !reference ||
        (!/^(?:\/|\.{1,2}[/\\])/.test(reference.path) &&
          !fileReference(reference.path.split(/[/\\]/).at(-1) ?? ''))
      )
        return candidate;
      return prefix + fileLink(text, reference.path, reference.line) + rest.slice(text.length);
    },
  );
}

// Marked follows CommonMark's delimiter-flanking rules, which leave emphasis
// literal when punctuation closes it directly before CJK prose (for example,
// `**结论。**下一句`). Model output commonly uses that form, so recognize the
// otherwise unambiguous strong span without changing code spans or fenced code.
const adjacentPunctuationStrong = {
  name: 'adjacentPunctuationStrong',
  level: 'inline' as const,
  start(source: string) {
    const index = source.indexOf('**');
    return index < 0 ? undefined : index;
  },
  tokenizer(this: TokenizerThis, source: string) {
    const match = source.match(/^\*\*(?!\*)(?=\S)([\s\S]*?\S)(?<!\*)\*\*(?!\*)(?=\S)/u);
    const content = match?.[1];
    if (!content || !/[\p{P}\p{S}]/u.test(content.at(-1)!)) return;
    return {
      type: 'strong' as const,
      raw: match[0],
      text: content,
      tokens: this.lexer.inlineTokens(content),
    };
  },
  renderer(this: RendererThis, { tokens }: { tokens: Token[] }) {
    return `<strong>${this.parser.parseInline(tokens)}</strong>`;
  },
};

let inLink = false;
// Raw model HTML stays inert; only HTTP(S) Markdown images are displayable.
// Local paths need an explicit resource resolver, not browser-relative requests.
const parser = new Marked({
  gfm: true,
  breaks: true,
  extensions: [adjacentPunctuationStrong],
  tokenizer: {
    url(source) {
      // GFM's bare URL matcher otherwise includes Chinese punctuation and following prose.
      const boundary = source.search(/[，。！？；：、（）【】《》「」『』]/);
      return Tokenizer.prototype.url.call(this, boundary < 0 ? source : source.slice(0, boundary));
    },
  },
  renderer: {
    checkbox({ checked }) {
      return `<span class="task-check${checked ? ' checked' : ''}" role="img" aria-label="${checked ? '已完成' : '未完成'}">${checked ? checkSvg : ''}</span>`;
    },
    html({ text }) {
      return escapeHtml(text);
    },
    image({ text, href, title }) {
      if (!/^https?:\/\//i.test(href)) return escapeHtml(text);
      const alt = escapeHtml(text);
      return `<img src="${escapeHtml(href)}" alt="${alt}"${title ? ` title="${escapeHtml(title)}"` : ''} loading="lazy" referrerpolicy="no-referrer" data-image-preview tabindex="0" role="button" aria-label="预览图片：${alt || '图片'}">`;
    },
    link({ href, tokens }) {
      let label: string;
      const previous = inLink;
      inLink = true;
      try {
        label = this.parser.parseInline(tokens);
      } finally {
        inLink = previous;
      }
      const reference = href.startsWith('#') ? undefined : fileReference(href);
      return /^https?:\/\//i.test(href)
        ? webLink(label, href)
        : reference
          ? fileLink(label, reference.path, reference.line)
          : href && !/^(?:[\w+.-]+:|\/\/|#)/.test(href)
            ? fileLink(label, href)
            : label;
    },
    text(token) {
      if (inLink || token.type === 'escape' || ('tokens' in token && token.tokens)) return false;
      return linkFiles(Renderer.prototype.text.call(this, token));
    },
    codespan({ text }) {
      const label = `<code>${escapeHtml(text)}</code>`;
      if (!inLink && /^https?:\/\/\S+$/i.test(text)) return webLink(label, text);
      const reference = inLink ? undefined : fileReference(text);
      return reference ? fileLink(label, reference.path, reference.line) : label;
    },
    heading({ depth, tokens }) {
      const level = Math.min(depth + 1, 6);
      return `<h${level}>${this.parser.parseInline(tokens)}</h${level}>`;
    },
    code({ text, lang, raw }) {
      const language = lang?.trim().split(/\s/)[0] || 'text';
      const preview = language.toLowerCase() === 'mermaid' ? '<div data-mermaid-preview></div>' : '';
      return `<div class="code-card"><div class="code-heading"><span>${escapeHtml(language)}</span><span class="code-actions" data-code-actions></span></div><pre class="code-block" tabindex="0" aria-label="${escapeHtml(language)} 代码"><code data-language="${escapeHtml(preview ? 'mermaid' : language)}" data-code-complete="${codeFenceComplete(raw)}">${escapeHtml(text)}</code></pre>${preview}</div>`;
    },
    table(token) {
      const header = token.header.map((cell) => this.tablecell(cell)).join('');
      const body = token.rows
        .map((row) => `<tr>${row.map((cell) => this.tablecell(cell)).join('')}</tr>`)
        .join('');
      return `<div class="table-scroll" tabindex="0" role="region" aria-label="表格"><table><thead><tr>${header}</tr></thead><tbody>${body}</tbody></table></div>`;
    },
  },
});
export function codeFenceComplete(raw: string): boolean {
  const fence = raw.match(/^ {0,3}(`{3,}|~{3,})/);
  if (!fence) return true; // Indented code has no closing delimiter.
  const end = raw.trimEnd();
  if (!end.includes('\n')) return false;
  const closing = end.split('\n').at(-1) ?? '';
  return new RegExp(`^ {0,3}${fence[1][0]}{${fence[1].length},}[ \\t]*$`).test(closing);
}

export function repairMarkdown(source: string) {
  return remend(source, { linkMode: 'text-only', inlineKatex: false, htmlTags: false });
}

export function markdownTokens(source: string, streaming = false) {
  return parser.lexer(streaming ? repairMarkdown(source) : source);
}

function sanitizeMarkdown(html: string): string {
  // Node characterization tests use the escaped renderer; browsers additionally sanitize output.
  return typeof window === 'undefined'
    ? html
    : DOMPurify.sanitize(html, { ADD_ATTR: ['target', 'tabindex'] });
}

export function markdownHtml(tokens: Token[]): string {
  return sanitizeMarkdown(parser.parser(tokens));
}

type RenderedListItem = { raw: string; html: string };

export function markdownListHtml(list: Tokens.List, previous: readonly RenderedListItem[] = []) {
  // Marked still resolves the whole list (including nested tokens and reference definitions).
  // Compare rendered items, not source lines: unchanged source can acquire new markup.
  const { renderer } = new Parser(parser.defaults);
  const items = list.items.map((item, index) => {
    const raw = renderer.listitem(item);
    const cached = previous[index];
    return cached?.raw === raw ? cached : { raw, html: sanitizeMarkdown(raw) };
  });
  // Only independently sanitized items enter this trusted list shell.
  const tag = list.ordered ? 'ol' : 'ul';
  const start = list.ordered && list.start !== 1 ? ` start="${escapeHtml(list.start)}"` : '';
  return { items, html: `<${tag}${start}>\n${items.map(({ html }) => html).join('')}</${tag}>\n` };
}

export function markdown(text: unknown, streaming = false): string {
  // Keep the display helper's existing nullish and arbitrary-value coercion.
  // oxlint-disable-next-line typescript/no-base-to-string
  return `<div class="prose markdown">${markdownHtml(markdownTokens(String(text ?? ''), streaming))}</div>`;
}
export { shortNumber, formatTokensPerSecond, formatDuration } from './format-numbers';
