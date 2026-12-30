import type { JSX } from 'solid-js';
import { collapsed, constrainWidths, widths } from '../layout';
import { onCleanup, onMount } from 'solid-js';
import { WindowControls } from './desktop';
import { ResizeHandle } from './resize-handle';

/** Presentation only; the caller owns navigation, panels and their data. */
export function WorkspaceShell(props: {
  conversation?: boolean;
  rightPanel: boolean;
  board?: boolean;
  busy?: boolean;
  children: JSX.Element;
}) {
  onMount(() => {
    constrainWidths();
    window.addEventListener('resize', constrainWidths);
    onCleanup(() => window.removeEventListener('resize', constrainWidths));
  });
  return (
    <div class="app-shell" classList={{ 'has-conversation': props.conversation }} aria-busy={props.busy}>
      <div
        class="workspace-grid"
        classList={{
          'left-collapsed': collapsed().left,
          'right-collapsed': collapsed().right,
          'without-project': !props.rightPanel,
          'board-workspace': props.board,
        }}
        style={{ '--left-width': `${widths().left}px`, '--right-width': `${widths().right}px` }}
      >
        {props.children}
        <WindowControls />
        <ResizeHandle side="left" />
        <ResizeHandle side="right" />
      </div>
    </div>
  );
}
