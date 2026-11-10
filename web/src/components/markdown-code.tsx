import { createEffect, createMemo, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { actions } from '../actions';
import type { CodeHighlighter } from '../highlight';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import { patchMarkdownChildren } from './markdown-dom';
import { Mermaid } from './mermaid';

/** Owns one code block's async highlighting, controls and optional diagram.
 * The HTML shell can live inside a list/quote; its stable code node is the identity.
 */
export function MarkdownCode(props: { code: HTMLElement; revision: number; streaming: boolean }) {
  const source = createMemo(() => (props.revision, props.code.textContent ?? ''));
  const language = props.code.dataset.language ?? 'text';
  const streaming = () => (props.revision, props.streaming && props.code.dataset.codeComplete !== 'true');
  const card = props.code.closest('.code-card')!;
  const toolbar = card.querySelector<HTMLElement>('[data-code-actions]')!;
  const preview = card.querySelector<HTMLElement>('[data-mermaid-preview]');
  let pending = Promise.resolve();
  let highlighter: Promise<CodeHighlighter> | undefined;
  createEffect(() => {
    const text = source();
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
      if (cancelled) return;
      const html = await render(text);
      if (cancelled || !props.code.isConnected) return;
      const template = document.createElement('template');
      template.innerHTML = html;
      const desired = props.code.cloneNode(false) as HTMLElement;
      desired.append(template.content);
      // Force traversal here: the generic rich-text patcher preserves equal code.
      patchMarkdownChildren(props.code, desired);
    });
    pending = task.catch(() => {
      /* Missing languages/chunks keep readable source. */
    });
  });
  return (
    <>
      <Portal mount={toolbar}>
        <IconButton
          class="copy-button"
          data-copy-code
          aria-label="复制代码"
          tooltip="复制代码"
          onClick={() => actions.copyText(source())}
        >
          <Icon name="copy" />
        </IconButton>
      </Portal>
      <Show when={preview}>
        {(mount) => <Mermaid mount={mount()} toolbar={toolbar} source={source()} streaming={streaming()} />}
      </Show>
    </>
  );
}
