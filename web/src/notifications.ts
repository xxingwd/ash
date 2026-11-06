import { createSignal } from 'solid-js';
import type { Session } from './protocol';
import { openedSessionId } from './store';
import { readPreference, writePreference } from './preferences';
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
export { notificationPermission };
export const notificationsEnabled = () => choice() === true;
let registration: Promise<ServiceWorkerRegistration> | undefined;
let firstOpenActivation: (() => void) | undefined;
let permissionRequest: Promise<NotificationPermission> | undefined;
let notificationOperation = 0;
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
function remember(enabled: boolean) {
  setChoice(enabled);
  writePreference(preference, String(enabled));
}
/** Start the first-open prompt only after a user activation; later changes stay in Settings. */
export function requestNotificationsOnFirstOpen() {
  if (!notificationsSupported || choice() !== null) return;
  if (Notification.permission === 'denied') {
    remember(false);
    return;
  }
  if (Notification.permission === 'granted') {
    void enableNotifications(true).catch(() => {
      // A worker failure after grant stays unset and retries on the next startup.
    });
    return;
  }
  // Permission requests need a user activation in browsers such as Firefox. Do not
  // turn an unprompted browser refusal into a persisted preference; the first user
  // interaction supplies the activation and opens the normal permission prompt.
  firstOpenActivation = () => {
    clearFirstOpenActivation();
    void enableNotifications(true).catch(() => {
      // Permission failure is handled by enableNotifications; worker failure stays unset.
    });
  };
  window.addEventListener('pointerdown', firstOpenActivation, { once: true, capture: true });
  window.addEventListener('keydown', firstOpenActivation, { once: true, capture: true });
}
function clearFirstOpenActivation() {
  if (!firstOpenActivation) return;
  window.removeEventListener('pointerdown', firstOpenActivation, true);
  window.removeEventListener('keydown', firstOpenActivation, true);
  firstOpenActivation = undefined;
}
function requestPermission() {
  return (permissionRequest ??= Promise.resolve(
    Notification.permission === 'default' ? Notification.requestPermission() : Notification.permission,
  ).finally(() => {
    permissionRequest = undefined;
  }));
}
export async function enableNotifications(enabled: boolean) {
  clearFirstOpenActivation();
  const operation = ++notificationOperation;
  if (enabled) {
    if (!notificationsSupported) return;
    try {
      setPermission(await requestPermission());
    } catch (error) {
      if (operation === notificationOperation) remember(false);
      throw error;
    }
    if (operation !== notificationOperation) return;
    if (notificationPermission() !== 'granted') {
      remember(false);
      return;
    }
    await worker();
    if (operation !== notificationOperation) return;
  }
  remember(enabled);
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
    case 'cancelled':
    case 'yielded':
    case 'preserved':
      return;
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
