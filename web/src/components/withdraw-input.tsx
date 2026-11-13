import { actions } from '../actions';
import { targetReady, viewOf } from '../pane-target';
import { usePane } from '../session-context';
import { header, interactionLocked } from '../store';
import { Icon } from './icon';
import { IconButton } from './icon-button';

/** Claimed and received user inputs share the same branch-edit operation. */
export function WithdrawInput(props: { id: string }) {
  const pane = usePane();
  const busy = () => {
    header.version();
    const view = viewOf(pane.target());
    return interactionLocked(view) || !!view?.pendingBranch || !targetReady(pane.target());
  };
  return (
    <IconButton
      variant="action"
      aria-label="撤回输入"
      tooltip="撤回编辑"
      disabled={busy()}
      onClick={() => {
        const view = viewOf(pane.target());
        if (view) void actions.branch('edit', props.id, { paneId: pane.paneId, view });
      }}
    >
      <Icon name="undo" />
    </IconButton>
  );
}
