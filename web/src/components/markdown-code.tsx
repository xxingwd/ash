import { createEffect, createMemo, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { actions } from '../actions';
import type { CodeHighlighter } from '../highlight';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { patchMarkdownChildren, patchMarkdownPrefix, readMarkdownCode } from './markdown-dom';
import { Mermaid } from './mermaid';

/** Owns one code block's async highlighting, controls and optional diagram.
 * The HTML shell can live inside a list/quote; its stable code node is the identity.
 */
export function MarkdownCode(props: { code: HTMLElement; revision: number; streaming: boolean }) {
  const code = props.code;
  const source = createMemo(() => (props.revision, readMarkdownCode(code)));
  const language = code.dataset.language ?? 'text';
  const streaming = () => (props.revision, props.streaming && code.dataset.codeComplete !== 'true');
  const card = code.closest('.code-card')!;
  const toolbar = card.querySelector<HTMLElement>('[data-code-actions]')!;
  const preview = card.querySelector<HTMLElement>('[data-mermaid-preview]');
  let pending = Promise.resolve();
  let highlighter: Promise<CodeHighlighter | undefined> | undefined;
  let stableEnd: ChildNode | null = null;
  createEffect(() => {
    const { text, generation } = source();
    if (language === 'mermaid') return;
    let cancelled = false;
    onCleanup(() => {
      cancelled = true;
    });
    // A tokenizer has mutable stream state. Serialize its calls and skip work
    // superseded while the local grammar chunk was loading.
    const task = pending.then(async () => {
      if (cancelled) return;
      highlighter ??= import('../highlight').then(({ createCodeHighlighter }) =>
        createCodeHighlighter(language),
      );
      const render = await highlighter;
      if (!render || cancelled) return;
      await render(text, generation, ({ reset, stable, tail }) => {
        if (cancelled || !code.isConnected) return false;
        const template = document.createElement('template');
        // Parse separately so a plain-text line ending and an unfinished line
        // cannot become one Text node straddling the stable boundary.
        template.innerHTML = stable;
        stableEnd = patchMarkdownPrefix(code, template.content, reset ? null : stableEnd);
        template.innerHTML = tail;
        patchMarkdownChildren(code, template.content, stableEnd);
        return true;
      });
    });
    pending = task.catch(() => {
      /* Missing languages/chunks keep readable source. */
    });
  });
  return (
    <>
      <Portal mount={toolbar}>
        <IconButton
          variant="copy"
          data-copy-code
          aria-label="复制代码"
          tooltip="复制代码"
          onClick={() => actions.copyText(source().text)}
        >
          <Icon name="copy" />
        </IconButton>
      </Portal>
      <Show when={preview}>
        {(mount) => (
          <Mermaid mount={mount()} toolbar={toolbar} source={source().text} streaming={streaming()} />
        )}
      </Show>
    </>
  );
}
