import { Button } from '@kobalte/core/button';
import { createSignal, onCleanup, onMount, type JSX, type Signal } from 'solid-js';
import { createMediaQuery } from '../media';
import styles from './split-pane.module.css';

// Match the separator track in split-pane.module.css when reserving space for the detail.
const separatorWidth = 4;
const defaultSidebarWidth = 156;

/** Retains both panes while the browser changes width or hides its navigation. */
export function SplitPane(props: {
  name: 'files' | 'git';
  width: Signal<number | undefined>;
  collapsed?: boolean;
  separatorLabel: string;
  navigation: JSX.Element;
  children: JSX.Element;
}) {
  const compact = createMediaQuery('(pointer: coarse), (max-width: 1050px)');
  const [hostWidth, setHostWidth] = createSignal(0);
  const min = () => (props.name === 'git' ? 148 : 104);
  const detailMin = () => (compact() ? (props.name === 'git' ? 196 : 192) : 112);
  const max = () => Math.max(min(), hostWidth() - detailMin() - separatorWidth);
  const size = () => props.width[0]() ?? defaultSidebarWidth;
  const stacked = () => hostWidth() < size() + detailMin() + separatorWidth;
  const resize = (value: number) => props.width[1](Math.max(min(), Math.min(max(), value)));
  let root!: HTMLDivElement;
  let drag: { x: number; size: number; pointer: number } | undefined;
  const finish = () => {
    if (!drag) return;
    drag = undefined;
    document.documentElement.classList.remove('resizing-panels');
  };
  onMount(() => {
    const observer = new ResizeObserver(() => setHostWidth(root.clientWidth));
    setHostWidth(root.clientWidth);
    observer.observe(root);
    onCleanup(() => observer.disconnect());
  });
  onCleanup(finish);
  return (
    <div
      class={`resource-layout ${styles.layout}`}
      tabIndex={-1}
      data-resource={props.name}
      classList={{
        [styles.collapsed]: props.collapsed,
        [styles.stacked]: stacked(),
      }}
      ref={root}
      style={{ '--navigation-size': `${size()}px` }}
    >
      <div class="resource-preview">{props.children}</div>
      <Button
        as="div"
        role="separator"
        class="tree-resize"
        tabIndex={0}
        aria-label={props.separatorLabel}
        aria-orientation="vertical"
        aria-valuemin={min()}
        aria-valuemax={max()}
        aria-valuenow={Math.round(size())}
        aria-valuetext={`${Math.round(size())} 像素`}
        onDblClick={() => resize(defaultSidebarWidth)}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          drag = { x: event.clientX, size: size(), pointer: event.pointerId };
          event.currentTarget.setPointerCapture(event.pointerId);
          document.documentElement.classList.add('resizing-panels');
          event.preventDefault();
        }}
        onPointerMove={(event) => {
          if (drag?.pointer !== event.pointerId || hostWidth() === 0) return;
          resize(drag.size + drag.x - event.clientX);
        }}
        onPointerUp={finish}
        onPointerCancel={finish}
        onLostPointerCapture={finish}
        onKeyDown={(event) => {
          if (event.key === 'Home') resize(defaultSidebarWidth);
          else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
            const direction = event.key === 'ArrowLeft' ? 1 : -1;
            resize(size() + direction * (event.shiftKey ? 40 : 10));
          } else return;
          event.preventDefault();
        }}
      />
      <div class="resource-navigation">{props.navigation}</div>
    </div>
  );
}
