import { afterEach, expect, it, vi } from 'vite-plus/test';

vi.mock('./store', () => ({ openedSessionId: () => null }));
vi.mock('./overlays', () => ({ setNotice: vi.fn() }));
vi.mock('./navigation', () => ({ sessionPath: (id: string) => `/sessions/${id}` }));

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

it('keeps notifications disabled when an earlier worker registration completes', async () => {
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  vi.stubGlobal('isSecureContext', true);
  vi.stubGlobal('Notification', { permission: 'granted' });
  let finishRegistration!: (registration: ServiceWorkerRegistration) => void;
  const pending = new Promise<ServiceWorkerRegistration>((resolve) => {
    finishRegistration = resolve;
  });
  const register = vi.fn(() => pending);
  const registration = {} as ServiceWorkerRegistration;
  vi.stubGlobal('navigator', { serviceWorker: { register, ready: Promise.resolve(registration) } });

  const { enableNotifications, notificationsEnabled } = await import('./notifications');
  const enabling = enableNotifications(true);
  await vi.waitFor(() => expect(register).toHaveBeenCalledOnce());
  await enableNotifications(false);
  finishRegistration(registration);
  await enabling;

  expect(notificationsEnabled()).toBe(false);
  expect(storage.get('ash.notifications')).toBe('false');
});
