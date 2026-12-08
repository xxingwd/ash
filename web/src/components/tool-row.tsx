import { createSignal, onCleanup, onMount, Show, type JSX } from 'solid-js';
import styles from './tool-row.module.css';

/** Shared presentation for a tool call and the live heading of its group. */
export function ToolRow(props: {
  name?: JSX.Element;
  description?: string;
  active?: boolean;
  children?: JSX.Element;
}) {
  let preview!: HTMLSpanElement;
  let content!: HTMLSpanElement;
  const [clipped, setClipped] = createSignal(false);
  onMount(() => {
    const measure = () => setClipped(preview.scrollWidth > preview.clientWidth);
    const resize = new ResizeObserver(measure);
    resize.observe(preview);
    resize.observe(content);
    measure();
    onCleanup(() => resize.disconnect());
  });
  return (
    <span
      class={`tool-card-header ${styles.row}`}
      classList={{ 'text-shimmer': props.active, [styles.fade]: clipped() }}
    >
      <Show when={props.name}>
        <span class={styles.name}>{props.name}</span>
      </Show>
      <span ref={preview} class={`tool-preview ${styles.preview}`}>
        <span ref={content} class={styles.content}>
          <Show when={props.description} fallback={props.children}>
            <span class={`tool-hint tool-summary-text ${styles.description}`} title={props.description}>
              {props.description}
            </span>
          </Show>
        </span>
      </span>
    </span>
  );
}
