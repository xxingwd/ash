import { createHighlighterCore } from 'shiki/core';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';
import { ShikiStreamTokenizer } from '@shikijs/stream';
import { escapeHtml } from './format';
import { codeTheme } from './code-view';

const languages = {
  rust: () => import('@shikijs/langs/rust'),
  javascript: () => import('@shikijs/langs/javascript'),
  typescript: () => import('@shikijs/langs/typescript'),
  tsx: () => import('@shikijs/langs/tsx'),
  jsx: () => import('@shikijs/langs/jsx'),
  bash: () => import('@shikijs/langs/bash'),
  python: () => import('@shikijs/langs/python'),
  json: () => import('@shikijs/langs/json'),
  html: () => import('@shikijs/langs/html'),
  css: () => import('@shikijs/langs/css'),
  markdown: () => import('@shikijs/langs/markdown'),
  toml: () => import('@shikijs/langs/toml'),
  yaml: () => import('@shikijs/langs/yaml'),
  diff: () => import('@shikijs/langs/diff'),
};
const aliases: Record<string, string> = {
  js: 'javascript',
  ts: 'typescript',
  sh: 'bash',
  shell: 'bash',
  py: 'python',
  md: 'markdown',
  yml: 'yaml',
  rs: 'rust',
};
const highlighter = createHighlighterCore({
  themes: [import('@shikijs/themes/github-light'), import('@shikijs/themes/github-dark')],
  langs: [],
  engine: createJavaScriptRegexEngine(),
});
const loading = new Map<string, Promise<unknown>>();
export type CodeHighlighter = (text: string) => Promise<string>;
export async function createCodeHighlighter(hint: string): Promise<CodeHighlighter> {
  const language = aliases[hint] ?? hint;
  if (!Object.hasOwn(languages, language)) return async (text) => escapeHtml(text);
  const instance = await highlighter;
  if (!loading.has(language))
    loading.set(language, instance.loadLanguage(languages[language as keyof typeof languages]()));
  await loading.get(language);
  const tokenizer = new ShikiStreamTokenizer({
    highlighter: instance,
    lang: language,
    themes: codeTheme(),
    defaultColor: false,
  });
  let previous = '',
    html = '';
  return async (text) => {
    if (text === previous) return html;
    if (!text.startsWith(previous)) {
      tokenizer.clear();
      previous = '';
    }
    await tokenizer.enqueue(text.slice(previous.length));
    previous = text;
    html = [...tokenizer.tokensStable, ...tokenizer.tokensUnstable]
      .map((token) => {
        const content = escapeHtml(token.content);
        const style = Object.entries(token.htmlStyle ?? {})
          .map(([name, value]) => `${name}:${value}`)
          .join(';');
        return style ? `<span style="${escapeHtml(style)}">${content}</span>` : content;
      })
      .join('');
    return html;
  };
}
