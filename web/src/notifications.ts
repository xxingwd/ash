import { createSignal } from 'solid-js';
import { openedSessionId } from './store';
import { setNotice } from './overlays';
import { sessionPath } from './navigation';
import { createNotificationClient } from './notification-client';
export { completionText } from './session-completion';

const client = createNotificationClient({
  isViewing: (id) => openedSessionId() === id,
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
export const notifyCompletion = client.notifyCompletion;
