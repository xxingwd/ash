import { Button } from '@kobalte/core/button';
import { createSignal, Show } from 'solid-js';
import { enableNotifications, notificationSetupNeeded } from '../notifications';
import { restoreOverlayFocus, setNotice } from '../overlays';

/** Offer permission on first entry without taking focus away from the workspace. */
export function NotificationPrompt() {
  const [busy, setBusy] = createSignal(false);
  async function choose(enabled: boolean) {
    const previous = document.activeElement as HTMLElement;
    setBusy(true);
    try {
      await enableNotifications(enabled);
    } catch {
      setNotice('无法开启通知，请检查浏览器网站权限后重试。');
    } finally {
      setBusy(false);
      if (!notificationSetupNeeded() && document.activeElement === document.body)
        restoreOverlayFocus(previous);
    }
  }
  return (
    <Show when={notificationSetupNeeded()}>
      <section class="notification-prompt" aria-label="开启任务通知">
        <span>任务完成时通知你</span>
        <div>
          <Button class="secondary-button" disabled={busy()} onClick={() => choose(true)}>
            开启通知
          </Button>
          <Button class="secondary-button" disabled={busy()} onClick={() => choose(false)}>
            暂不开启
          </Button>
        </div>
      </section>
    </Show>
  );
}
