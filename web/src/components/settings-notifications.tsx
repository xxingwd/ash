import { Button } from '@kobalte/core/button';
import { createSignal, onCleanup, onMount } from 'solid-js';
import {
  enableNotifications,
  notificationPermission,
  notificationsEnabled,
  notificationsSupported,
  refreshNotificationPermission,
} from '../notifications';
import { setNotice } from '../overlays';

export function NotificationsSettings() {
  const [busy, setBusy] = createSignal(false);
  onMount(refreshNotificationPermission);
  window.addEventListener('focus', refreshNotificationPermission);
  onCleanup(() => window.removeEventListener('focus', refreshNotificationPermission));
  const description = () =>
    !notificationsSupported
      ? '当前环境不支持系统通知，请使用支持通知的浏览器并通过 HTTPS 或 localhost 访问。'
      : notificationPermission() === 'denied'
        ? '通知已被浏览器阻止，请先在网站权限中允许通知。'
        : '任务完成或失败时提醒；正在查看的会话不打扰，手动取消和子 Agent 不单独提醒。';
  async function toggle() {
    setBusy(true);
    try {
      await enableNotifications(!notificationsEnabled());
    } catch {
      setNotice('无法开启通知，请检查浏览器网站权限后重试。');
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <p class="settings-description">{description()}</p>
      <Button
        class="secondary-button"
        aria-pressed={notificationsEnabled() && notificationPermission() === 'granted'}
        disabled={
          busy() ||
          (!notificationsEnabled() && (!notificationsSupported || notificationPermission() === 'denied'))
        }
        onClick={toggle}
      >
        {notificationsEnabled() ? '关闭任务通知' : '开启任务通知'}
      </Button>
      <p class="settings-description">需要保持页面打开；关闭页面后不会发送离线推送。</p>
    </>
  );
}
