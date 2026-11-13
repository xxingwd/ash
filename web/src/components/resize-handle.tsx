import { Button } from '@kobalte/core/button';
import { onCleanup } from 'solid-js';
import {
  widths,
  resizeSide,
  saveWidths,
  resetWidth,
  minWidth,
  maxWidth,
  viewport,
  type Side,
} from '../layout';

export function ResizeHandle(props: { side: Side }) {
  let drag: { x: number; width: number; pointer: number } | undefined;
  function finish() {
    if (!drag) return;
    drag = undefined;
    document.documentElement.classList.remove('resizing-panels');
    saveWidths();
  }
  onCleanup(finish);
  return (
    <Button
      as="div"
      role="separator"
      tabIndex={0}
      class={`resize-handle resize-${props.side}`}
      aria-label={props.side === 'left' ? '调整项目侧栏宽度' : '调整工作区侧栏宽度'}
      aria-orientation="vertical"
      aria-valuemin={minWidth(props.side)}
      aria-valuemax={maxWidth(props.side, viewport())}
      aria-valuenow={widths()[props.side]}
      onDblClick={() => resetWidth(props.side)}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        drag = { x: event.clientX, width: widths()[props.side], pointer: event.pointerId };
        event.currentTarget.setPointerCapture(event.pointerId);
        document.documentElement.classList.add('resizing-panels');
        event.preventDefault();
      }}
      onPointerMove={(event) => {
        if (drag?.pointer === event.pointerId)
          resizeSide(props.side, drag.width + (event.clientX - drag.x) * (props.side === 'left' ? 1 : -1));
      }}
      onPointerUp={finish}
      onPointerCancel={finish}
      onLostPointerCapture={finish}
      onKeyDown={(event) => {
        if (event.key === 'Home') resetWidth(props.side);
        else if (event.key === 'ArrowLeft' || event.key === 'ArrowRight')
          resizeSide(
            props.side,
            widths()[props.side] +
              (event.key === 'ArrowRight' ? 1 : -1) *
                (props.side === 'left' ? 1 : -1) *
                (event.shiftKey ? 40 : 10),
          );
        else return;
        event.preventDefault();
        saveWidths();
      }}
    />
  );
}
