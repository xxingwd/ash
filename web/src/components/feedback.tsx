import { IconButton } from './icon-button';
import { Alert } from '@kobalte/core/alert';
import { Toast, toaster } from '@kobalte/core/toast';
import { notice, setNotice } from '../overlays';
import { Icon } from './icon';
import styles from './feedback.module.css';

export function Notice() {
  return (
    <Alert id="notice" class="notice" classList={{ hidden: !notice() }}>
      <span id="notice-text">{notice()}</span>
      <IconButton id="dismiss-notice" class="icon-button" aria-label="关闭提示" onClick={() => setNotice('')}>
        <Icon name="close" />
      </IconButton>
    </Alert>
  );
}
export function toast(message: string) {
  toaster.clear();
  toaster.show((props) => (
    <Toast toastId={props.toastId} id="toast" class={`toast ${styles.toast}`}>
      <Toast.Description>{message}</Toast.Description>
    </Toast>
  ));
}
export function ToastRegion() {
  return (
    <Toast.Region duration={3500} limit={1} aria-label="操作提示">
      <Toast.List class={`toast-list ${styles.list}`} />
    </Toast.Region>
  );
}
