import { createSignal } from 'solid-js';
import type { Session } from './protocol';
import { openedSessionId, readPreference, writePreference } from './store';
import { setNotice } from './overlays';
import { sessionPath } from './navigation';

const preference = 'ash.notifications';
export const notificationsSupported =
  globalThis.isSecureContext === true && typeof Notification !== 'undefined' && 'serviceWorker' in navigator;
const readChoice = () => {
  const saved = readPreference(preference);
  return saved === null ? null : saved === 'true';
};
const [choice, setChoice] = createSignal(readChoice());
const [notificationPermission, setPermission] = createSignal<NotificationPermission>(
  notificationsSupported ? Notification.permission : 'default',
);
export const notificationsEnabled = () => choice() === true;
export const notificationSetupNeeded = () =>
  notificationsSupported && choice() === null && notificationPermission() !== 'denied';
export { notificationPermission };
let registration: Promise<ServiceWorkerRegistration> | undefined;
function worker() {
  return (registration ??= navigator.serviceWorker
    .register('/notifications.js')
    .then(() => navigator.serviceWorker.ready)
    .catch((error) => {
      registration = undefined;
      throw error;
    }));
}
export function refreshNotificationPermission() {
  setPermission(notificationsSupported ? Notification.permission : 'default');
  setChoice(readChoice());
}
export async function enableNotifications(enabled: boolean) {
  if (enabled) {
    if (!notificationsSupported) return;
    // Permission must be requested directly from the user's click, before other IO.
    setPermission(
      Notification.permission === 'default'
        ? await Notification.requestPermission()
        : Notification.permission,
    );
    if (notificationPermission() !== 'granted') {
      setChoice(false);
      writePreference(preference, 'false');
      return;
    }
    await worker();
  }
  setChoice(enabled);
  writePreference(preference, String(enabled));
}

/** Compare canonical facts, so overlapping subscriptions and reconnect snapshots deduplicate naturally. */
export function completionText(previous: Session | undefined, next: Session) {
  if (
    !previous?.active_message_id ||
    previous.selected_branch_id !== next.selected_branch_id ||
    next.active_message_id ||
    next.parent_id ||
    next.archived ||
    (next.queued > 0 && next.dispatch_enabled)
  )
    return;
  switch (next.last_result?.kind) {
    case 'stopped':
      return '任务已完成';
    case 'failed':
      return '任务执行失败，请查看会话';
    case 'interrupted':
    case 'truncated':
      return '任务已中断，请查看会话';
  }
}
function shouldNotify(session: Session) {
  return (
    notificationsSupported &&
    readPreference(preference) === 'true' &&
    Notification.permission === 'granted' &&
    (document.hidden || !document.hasFocus() || openedSessionId() !== session.id)
  );
}
export async function notifyCompletion(previous: Session | undefined, session: Session) {
  const body = completionText(previous, session);
  if (!body || !shouldNotify(session)) return;
  try {
    const registration = await worker();
    if (!shouldNotify(session)) return;
    await registration.showNotification(session.title || 'Ash', {
      body,
      tag: `ash:session:${session.id}`,
      data: { sessionId: session.id, url: sessionPath(session.id) },
    });
  } catch {
    setNotice('无法显示任务通知，请检查浏览器通知设置。');
  }
}
