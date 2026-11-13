import type { Session } from './protocol';
import { completionText } from './session-completion';
import { readPreference, writePreference } from './preferences';

/** Browser notification IO shared by both UI entrypoints. Each owns its navigation and feedback. */
export function createNotificationClient({
  isViewing,
  sessionUrl,
  onError,
}: {
  isViewing: (sessionId: string) => boolean;
  sessionUrl: (sessionId: string) => string;
  onError: (message: string) => void;
}) {
  const key = 'ash.notifications';
  const supported =
    globalThis.isSecureContext === true &&
    typeof Notification !== 'undefined' &&
    'serviceWorker' in navigator;
  const readChoice = () => {
    const value = readPreference(key);
    return value === null ? null : value === 'true';
  };
  let state = {
    choice: typeof window === 'undefined' ? null : readChoice(),
    permission: supported ? Notification.permission : ('default' as NotificationPermission),
    busy: false,
    error: '',
  };
  const listeners = new Set<() => void>();
  function publish(patch: Partial<typeof state>) {
    state = { ...state, ...patch };
    listeners.forEach((listener) => listener());
  }
  let registration: Promise<ServiceWorkerRegistration> | undefined;
  let permissionRequest: Promise<NotificationPermission> | undefined;
  let operation = 0;
  let firstActivation: (() => void) | undefined;

  function worker() {
    return (registration ??= navigator.serviceWorker
      .register('/notifications.js')
      .then(() => navigator.serviceWorker.ready)
      .catch((error) => {
        registration = undefined;
        throw error;
      }));
  }
  function clearActivation() {
    if (!firstActivation) return;
    window.removeEventListener('pointerdown', firstActivation, true);
    window.removeEventListener('keydown', firstActivation, true);
    firstActivation = undefined;
  }
  function remember(choice: boolean) {
    writePreference(key, String(choice));
    publish({ choice });
  }
  function refresh() {
    const choice = readChoice();
    const permission = supported ? Notification.permission : 'default';
    if (choice !== state.choice || permission === 'denied') {
      operation++;
      publish({ busy: false });
    }
    publish({ choice, permission });
    if (choice !== null) clearActivation();
  }
  async function enable(enabled: boolean) {
    clearActivation();
    const current = ++operation;
    publish({ busy: enabled, error: '' });
    try {
      if (enabled) {
        if (!supported) return;
        const permission = await (permissionRequest ??= Promise.resolve(
          Notification.permission === 'default' ? Notification.requestPermission() : Notification.permission,
        ).finally(() => {
          permissionRequest = undefined;
        })).catch((error) => {
          if (current === operation) remember(false);
          throw error;
        });
        if (current !== operation) return;
        publish({ permission });
        if (permission !== 'granted') {
          remember(false);
          return;
        }
        await worker();
        if (current !== operation) return;
      }
      remember(enabled);
    } catch (error) {
      if (current === operation) {
        publish({ error: '无法开启通知，请检查浏览器网站权限后重试。' });
        throw error;
      }
    } finally {
      if (current === operation) publish({ busy: false });
    }
  }

  /** Call once at page startup; permission prompts wait for a user activation. */
  function install() {
    refresh();
    window.addEventListener('focus', refresh);
    window.addEventListener('storage', (event) => {
      if (event.key === key || event.key === null) {
        operation++;
        publish({ busy: false });
        refresh();
      }
    });
    if (!supported || state.choice !== null) return;
    if (state.permission === 'denied') {
      remember(false);
      return;
    }
    const activate = () => {
      // First-open failures stay in settings; a failed worker can retry next startup.
      void enable(true).catch(() => {});
    };
    if (state.permission === 'granted') {
      activate();
      return;
    }
    firstActivation = activate;
    window.addEventListener('pointerdown', activate, { once: true, capture: true });
    window.addEventListener('keydown', activate, { once: true, capture: true });
  }
  function shouldNotify(session: Session) {
    return (
      supported &&
      readChoice() === true &&
      Notification.permission === 'granted' &&
      (document.hidden || !document.hasFocus() || !isViewing(session.id))
    );
  }
  async function notifyCompletion(previous: Session | undefined, session: Session) {
    const body = completionText(previous, session);
    if (!body || !shouldNotify(session)) return;
    try {
      const registration = await worker();
      if (!shouldNotify(session)) return;
      await registration.showNotification(session.title || 'Ash', {
        body,
        tag: `ash:session:${session.id}`,
        data: { sessionId: session.id, url: sessionUrl(session.id) },
      });
    } catch {
      onError('无法显示任务通知，请检查浏览器通知设置。');
    }
  }

  return {
    supported,
    getSnapshot: () => state,
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    enable,
    refresh,
    install,
    notifyCompletion,
  };
}
