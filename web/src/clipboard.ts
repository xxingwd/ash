import { toast } from './components/feedback';
import { preserveSelection } from './reading';

export async function copyText(text: string): Promise<boolean> {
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
      preserveSelection(document.body, () => {
        document.body.append(field);
        try {
          field.select();
          copied = document.execCommand('copy');
        } catch {
          /* The browser may also block the legacy command. */
        } finally {
          field.remove();
          previous?.focus({ preventScroll: true });
        }
      });
    }
    if (!copied) throw new Error('clipboard unavailable');
    toast('已复制到剪贴板');
    return true;
  } catch {
    toast('无法访问剪贴板，请手动选中复制。');
    return false;
  }
}
