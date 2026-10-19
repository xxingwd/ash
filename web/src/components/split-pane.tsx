import { Button } from '@kobalte/core/button';
import { createSignal, onCleanup, type JSX } from 'solid-js';

/** Two retained panes with a saved ratio; each pane owns its scroll position. */
export function SplitPane(props: {
  name: 'files' | 'git';
  storageKey?: string;
  collapsed?: boolean;
  navigation: JSX.Element;
  children: JSX.Element;
}) {
  const key = props.storageKey ?? `ash:split:${props.name}`;
  const clamp = (value: number) => Math.max(10, Math.min(60, value));
  const [ratio, setRatio] = createSignal(
    (() => {
      try {
        const saved = Number(localStorage.getItem(key));
        return saved ? clamp(saved) : 34;
      } catch {
        return 34;
      }
    })(),
  );
  let root!: HTMLDivElement;
  let drag: { x: number; ratio: number; width: number; pointer: number } | undefined;
  const save = () => {
    try {
      localStorage.setItem(key, String(ratio()));
    } catch {
      /* Storage is optional. */
    }
  };
  const finish = () => {
    drag = undefined;
    document.documentElement.classList.remove('resizing-panels');
    save();
  };
  onCleanup(finish);
  return (
    <div
      class="resource-layout"
      data-resource={props.name}
      classList={{ 'tree-hidden': props.collapsed }}
      ref={root}
      style={{ '--tree-ratio': `${ratio()}%` }}
    >
      <div class="resource-navigation">{props.navigation}</div>
      <Button
        as="div"
        role="separator"
        class="tree-resize"
        tabIndex={0}
        aria-label={props.name === 'files' ? '调整文件树与预览比例' : '调整 Git 树与差异比例'}
        aria-orientation="vertical"
        aria-valuemin={10}
        aria-valuemax={60}
        aria-valuenow={Math.round(ratio())}
        onDblClick={() => {
          setRatio(34);
          save();
        }}
        onPointerDown={(event) => {
          if (event.button !== 0) return;
          drag = { x: event.clientX, ratio: ratio(), width: root.clientWidth, pointer: event.pointerId };
          event.currentTarget.setPointerCapture(event.pointerId);
          document.documentElement.classList.add('resizing-panels');
          event.preventDefault();
        }}
        onPointerMove={(event) => {
          if (drag?.pointer === event.pointerId && drag.width > 0)
            setRatio(clamp(drag.ratio + ((event.clientX - drag.x) / drag.width) * 100));
        }}
        onPointerUp={finish}
        onPointerCancel={finish}
        onLostPointerCapture={finish}
        onKeyDown={(event) => {
          if (event.key === 'Home') setRatio(34);
          else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight')
            setRatio(clamp(ratio() + (event.key === 'ArrowRight' ? 1 : -1) * (event.shiftKey ? 10 : 2)));
          else return;
          event.preventDefault();
          save();
        }}
      />
      <div class="resource-preview">{props.children}</div>
    </div>
  );
}
