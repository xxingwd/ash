import { createSignal, onCleanup, onMount } from 'solid-js';

export function useCodeTheme() {
  const current = () => (document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light');
  const [theme, setTheme] = createSignal<'light' | 'dark'>(current());
  onMount(() => {
    const update = () => setTheme(current());
    window.addEventListener('ash-theme-change', update);
    onCleanup(() => window.removeEventListener('ash-theme-change', update));
  });
  return theme;
}
export const codeTheme = () => ({ light: 'github-light', dark: 'github-dark' }) as const;
export const codeStyles = `
  :host {
    --diffs-bg: var(--canvas);
    --diffs-font-family: var(--font-code);
    --diffs-header-font-family: var(--font-family);
    --diffs-font-size: 12px;
    --diffs-line-height: 22px;
    --diffs-tab-size: 4;
    --diffs-addition-color-override: var(--diff-added);
    --diffs-deletion-color-override: var(--diff-removed);
  }
`;
