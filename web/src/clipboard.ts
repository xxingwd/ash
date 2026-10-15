import { toast } from './components/feedback';

export async function copyText(text: string) {
  try {
    let copied = false;
    if (navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(text);
        copied = true;
      } catch {
        /* Try selection-based copying when permission is denied. */
      }
    }
    if (!copied) {
      const previous = document.activeElement as HTMLElement | null;
      const field = document.createElement('textarea');
      field.value = text;
      field.className = 'clipboard-field';
      document.body.append(field);
      field.select();
      try {
        copied = document.execCommand('copy');
      } finally {
        field.remove();
        previous?.focus({ preventScroll: true });
      }
    }
    if (!copied) throw new Error('clipboard unavailable');
    toast('已复制到剪贴板');
  } catch {
    toast('无法访问剪贴板，请手动选中复制。');
  }
}
