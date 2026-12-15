import { createSignal } from 'solid-js';
import type { Accessor } from 'solid-js';
import { setNotice } from './overlays';
import { sessionPath } from './navigation';
import { createNotificationClient } from './notification-client';

let viewing: Accessor<string | undefined> | undefined;
export function bindNotificationSession(sessionId: Accessor<string | undefined>) {
  viewing = sessionId;
  return () => {
    if (viewing === sessionId) viewing = undefined;
  };
}
const client = createNotificationClient({
  isViewing: (id) => viewing?.() === id,
  sessionUrl: sessionPath,
  onError: setNotice,
});
const [state, setState] = createSignal(client.getSnapshot());
client.subscribe(() => setState(client.getSnapshot()));
export const notificationsSupported = client.supported;
export const notificationPermission = () => state().permission;
export const notificationsEnabled = () => state().choice === true;
export const enableNotifications = client.enable;
export const refreshNotificationPermission = client.refresh;
export const requestNotificationsOnFirstOpen = client.install;
export const showCompletion = client.showCompletion;
