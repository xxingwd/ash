import { createHighlighterCore, type ThemedToken } from 'shiki/core';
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
type CodeHighlightPatch = { reset: boolean; stable: string; tail: string };
// An update whose view was superseded can keep tokenizing, but cannot advance
// the rendered prefix. Carry its newly stable HTML into the next accepted patch.
export type CodeHighlighter = (
  text: string,
  generation: number,
  apply: (patch: CodeHighlightPatch) => boolean,
) => Promise<void>;

function tokensToHtml(tokens: readonly ThemedToken[]): string {
  return tokens
    .map((token) => {
      const content = escapeHtml(token.content);
      const style = Object.entries(token.htmlStyle ?? {})
        .map(([name, value]) => `${name}:${value}`)
        .join(';');
      return style ? `<span style="${escapeHtml(style)}">${content}</span>` : content;
    })
    .join('');
}

export async function createCodeHighlighter(hint: string): Promise<CodeHighlighter | undefined> {
  const language = aliases[hint] ?? hint;
  if (!Object.hasOwn(languages, language)) return;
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
    previousGeneration: number | undefined,
    stable = '',
    tail = '',
    reset = true;
  return async (text, generation, apply) => {
    if (generation !== previousGeneration || !text.startsWith(previous)) {
      tokenizer.clear();
      previous = '';
      previousGeneration = generation;
      stable = tail = '';
      reset = true;
    }
    if (text !== previous) {
      const delta = await tokenizer.enqueue(text.slice(previous.length));
      // Shiki keeps a token history for callers that need it. The view already
      // owns that prefix; only the grammar state and unfinished line are needed.
      tokenizer.tokensStable.length = 0;
      stable += tokensToHtml(delta.stable);
      tail = tokensToHtml(delta.unstable);
      previous = text;
    }
    if (apply({ reset, stable, tail })) {
      stable = '';
      reset = false;
    }
  };
}
