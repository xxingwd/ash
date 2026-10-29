import { IconButton } from './icon-button';
import { collapsed, toggleSide, type Side } from '../layout';
import { drawer } from '../overlays';
import { createMediaQuery } from '../media';
import { Icon } from './icon';

export function SidebarToggle(props: { side: Side; disabled?: boolean }) {
  const left = props.side === 'left';
  const name = left ? 'projects' : 'agents';
  const label = left ? '项目与会话' : '工作区侧栏';
  const narrow = createMediaQuery(left ? '(max-width: 700px)' : '(max-width: 1050px)');
  return (
    <IconButton
      id={`toggle-${name}`}
      onClick={() => toggleSide(props.side)}
      class={`icon-button ${left ? 'mobile-toggle' : 'workspace-toggle'}`}
      classList={{ 'collapsed-toggle': left && collapsed().left }}
      aria-label={label}
      aria-expanded={drawer() === name || (!narrow() && !collapsed()[props.side])}
      tooltip={label}
      type="button"
      disabled={props.disabled}
    >
      <Icon name={left ? 'menu' : 'panel'} />
    </IconButton>
  );
}
