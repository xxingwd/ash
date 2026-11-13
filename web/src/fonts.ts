import { createSignal } from 'solid-js';
import { readPreference, writePreference } from './preferences';

import {
  fontSelection,
  fontFamily,
  readFontPreferences,
  type FontGroup,
  type FontPreferences,
} from './font-preferences';
export { fontGroups } from './font-preferences';

const key = 'ash.fonts';
function readFonts() {
  return readFontPreferences(readPreference(key));
}

const [fonts, setFonts] = createSignal<FontPreferences>(readFonts());
export { fonts };

function applyFonts() {
  document.documentElement.style.setProperty('--font-family', fontFamily(fonts()));
  window.dispatchEvent(new Event('ash-font-change'));
}

export function selectFonts(group: FontGroup, ids: string[]) {
  setFonts((previous) => ({
    ...previous,
    [group]: fontSelection(group, ids),
  }));
  writePreference(key, JSON.stringify(fonts()));
  applyFonts();
}

window.addEventListener('storage', (event) => {
  if (event.key === key || event.key === null) {
    setFonts(readFonts());
    applyFonts();
  }
});
applyFonts();
