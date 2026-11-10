import { Button } from '@kobalte/core/button';
import { createEffect, createMemo, createSignal, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import './mermaid.css';

export function Mermaid(props: {
  source: string;
  streaming?: boolean;
  mount: HTMLElement;
  toolbar: HTMLElement;
}) {
  const source = createMemo(() => props.source);
  const [dark, setDark] = createSignal(document.documentElement.dataset.theme === 'dark');
  const [result, setResult] = createSignal<{ source: string; svg: string }>();
  const [error, setError] = createSignal(false);
  const [showSource, setShowSource] = createSignal(false);
  const svg = createMemo(() => (result()?.source === source() ? result()?.svg : undefined));
  const themeChanged = () => setDark(document.documentElement.dataset.theme === 'dark');
  window.addEventListener('ash-theme-change', themeChanged);
  onCleanup(() => window.removeEventListener('ash-theme-change', themeChanged));

  createEffect(() => {
    const text = source(),
      theme = dark();
    setError(false);
    if (props.streaming || !text.trim()) return;
    let cancelled = false;
    onCleanup(() => {
      cancelled = true;
    });
    import('../mermaid')
      .then(({ renderMermaid }) => (cancelled ? undefined : renderMermaid(text, theme)))
      .then((rendered) => {
        if (!cancelled && rendered) setResult({ source: text, svg: rendered });
      })
      .catch(() => {
        if (!cancelled) setError(true);
      });
  });

  return (
    <>
      <Portal mount={props.toolbar}>
        <Show when={svg()}>
          <Button
            class="mermaid-toggle"
            aria-label={showSource() ? '显示 Mermaid 图表' : '显示 Mermaid 源码'}
            onClick={() => setShowSource(!showSource())}
          >
            {showSource() ? '图表' : '源码'}
          </Button>
        </Show>
      </Portal>
      <Portal mount={props.mount}>
        <div data-mermaid-view={svg() && !showSource() ? 'diagram' : 'source'}>
          <Show when={svg()}>
            {(content) => (
              <img class="mermaid-diagram" alt="Mermaid 图表" hidden={showSource()} src={content()} />
            )}
          </Show>
          <Show when={error()}>
            <div class="mermaid-error" role="status">
              Mermaid 图表无法渲染，请检查源码。
            </div>
          </Show>
        </div>
      </Portal>
    </>
  );
}
