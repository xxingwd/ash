import { Icon } from './icon';
import { IconButton } from './icon-button';
import styles from './return-to-bottom.module.css';

export function ReturnToBottom(props: { id: string; visible: boolean; onClick: () => void }) {
  return (
    <IconButton
      onClick={props.onClick}
      id={props.id}
      variant="floating"
      class={styles.button}
      classList={{ [styles.hidden]: !props.visible }}
      type="button"
      aria-label="回到底部"
      aria-hidden={!props.visible}
      tabIndex={props.visible ? 0 : -1}
      inert={!props.visible}
      disabled={!props.visible}
    >
      <Icon name="down" />
    </IconButton>
  );
}
