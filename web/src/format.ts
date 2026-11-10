import { fileReference } from './resource-target';
import { Marked, Renderer, Tokenizer, type Token } from 'marked';
import remend from 'remend';
import DOMPurify from 'dompurify';

export const escapeHtml = (value: unknown) =>
  String(value ?? '').replace(
    /[&<>"']/g,
    (character) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[character]!,
  );

function fileLink(label: string, path: string, line?: number) {
  return `<a href="#" data-resource-path="${escapeHtml(path)}"${line ? ` data-resource-line="${line}"` : ''} title="在侧栏查看 ${escapeHtml(path)}${line ? `:${line}` : ''}">${label}</a>`;
}

function webLink(label: string, url: string) {
  return `<a href="${escapeHtml(url)}" target="_blank" rel="noopener noreferrer" title="在侧栏预览网页">${label}</a>`;
}

function linkFiles(html: string) {
  // Match whole ASCII paths; Chinese prose and punctuation can sit directly beside them.
  // Bare words with slashes (and/or, MIME types, ratios) need a recognizable filename.
  return html.replace(
    /(?<![\w./\\:@%+-])(?:\.{1,2}[/\\]|[/\\])?[\w.-]+(?:[/\\][\w.-]+)*(?::\d+(?::\d+)?)?(?![\w/\\:])/g,
    (candidate) => {
      const text = candidate.replace(/\.+$/, '');
      const reference = fileReference(text);
      if (
        !reference ||
        (!/^(?:\/|\.{1,2}[/\\])/.test(reference.path) &&
          !fileReference(reference.path.split(/[/\\]/).at(-1) ?? ''))
      )
        return candidate;
      return fileLink(text, reference.path, reference.line) + candidate.slice(text.length);
    },
  );
}

let inLink = false;
// Raw model HTML/images stay inert. The same renderer handles completed and partial replies.
const parser = new Marked({
  gfm: true,
  breaks: true,
  tokenizer: {
    url(source) {
      // GFM's bare URL matcher otherwise includes Chinese punctuation and following prose.
      const boundary = source.search(/[，。！？；：、（）【】《》「」『』]/);
      return Tokenizer.prototype.url.call(this, boundary < 0 ? source : source.slice(0, boundary));
    },
  },
  renderer: {
    checkbox({ checked }) {
      return `<span class="task-check${checked ? ' checked' : ''}" role="img" aria-label="${checked ? '已完成' : '未完成'}">${checked ? '✓' : ''}</span>`;
    },
    html({ text }) {
      return escapeHtml(text);
    },
    image({ text }) {
      return escapeHtml(text);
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
  return remend(source, { linkMode: 'text-only', inlineKatex: false });
}

export function markdownTokens(source: string, streaming = false) {
  return parser.lexer(streaming ? repairMarkdown(source) : source);
}

export function markdownHtml(tokens: Token[]): string {
  const html = parser.parser(tokens);
  // Node characterization tests use the escaped renderer; browsers additionally sanitize output.
  return typeof window === 'undefined'
    ? html
    : DOMPurify.sanitize(html, { ADD_ATTR: ['target', 'tabindex'] });
}

export function markdown(text: unknown, streaming = false): string {
  return `<div class="prose markdown">${markdownHtml(markdownTokens(String(text ?? ''), streaming))}</div>`;
}
const numberFormatter = new Intl.NumberFormat('en', {
  notation: 'compact',
  maximumFractionDigits: 1,
});

export function shortNumber(value = 0) {
  return numberFormatter.format(value).toLowerCase();
}

export function formatTokensPerSecond(outputTokens: number, generationMs: number) {
  if (!generationMs || !outputTokens) return '—';
  return ((outputTokens * 1000) / generationMs).toFixed(1);
}

export function formatDuration(milliseconds: number) {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) return '';
  const seconds = Math.floor(milliseconds / 1000);
  const minutes = Math.floor(seconds / 60);
  if (minutes < 1) return `${seconds}s`;
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m ${seconds % 60}s`;
}
