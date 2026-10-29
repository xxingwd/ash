import { Button } from '@kobalte/core/button';
import { onCleanup, type JSX, type Signal } from 'solid-js';

/** Two retained panes; each panel owns its ratio and scroll position. */
export function SplitPane(props: {
  name: 'files' | 'git';
  ratio: Signal<number | undefined>;
  collapsed?: boolean;
  defaultRatio?: number;
  wideNavigation?: boolean;
  separatorLabel?: string;
  navigation: JSX.Element;
  children: JSX.Element;
}) {
  const clamp = (value: number) => Math.max(10, Math.min(60, value));
  const [savedRatio, setRatio] = props.ratio;
  const defaultRatio = () => props.defaultRatio ?? 34;
  const ratio = () => savedRatio() ?? defaultRatio();
  let root!: HTMLDivElement;
  let drag: { x: number; ratio: number; width: number; pointer: number } | undefined;
  const finish = () => {
    drag = undefined;
    document.documentElement.classList.remove('resizing-panels');
  };
  onCleanup(finish);
  return (
    <div
      class="resource-layout"
      tabIndex={-1}
      data-resource={props.name}
      classList={{ 'tree-hidden': props.collapsed, 'history-navigation': props.wideNavigation }}
      ref={root}
      style={{ '--tree-ratio': `${ratio()}%` }}
    >
      <div class="resource-navigation">{props.navigation}</div>
      <Button
        as="div"
        role="separator"
        class="tree-resize"
        tabIndex={0}
        aria-label={
          props.separatorLabel ?? (props.name === 'files' ? '调整文件树与预览比例' : '调整 Git 树与差异比例')
        }
        aria-orientation="vertical"
        aria-valuemin={10}
        aria-valuemax={60}
        aria-valuenow={Math.round(ratio())}
        onDblClick={() => {
          setRatio(defaultRatio());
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
          if (event.key === 'Home') setRatio(defaultRatio());
          else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight')
            setRatio(clamp(ratio() + (event.key === 'ArrowRight' ? 1 : -1) * (event.shiftKey ? 10 : 2)));
          else return;
          event.preventDefault();
        }}
      />
      <div class="resource-preview">{props.children}</div>
    </div>
  );
}
