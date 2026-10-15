import { defaultThemes, themeTokens } from './theme-config';

function applyTheme() {
  const root = document.documentElement;
  const variant = root.dataset.theme === 'dark' ? 'dark' : 'light';
  Object.entries(themeTokens(defaultThemes[variant])).forEach(([name, value]) =>
    root.style.setProperty(name, value),
  );
}
window.addEventListener('ash-theme-change', applyTheme);
applyTheme();
