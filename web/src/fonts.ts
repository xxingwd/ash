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
const textScaleKey = 'ash.text-scale';
export const textScaleRange = { min: 50, max: 150 };

function readTextScalePercent() {
  const scale = Number(readPreference(textScaleKey));
  const { min, max } = textScaleRange;
  return scale >= min / 100 && scale <= max / 100 ? Math.round((scale + Number.EPSILON) * 100) : 100;
}

const [textScalePercent, setTextScalePercent] = createSignal(readTextScalePercent());
export { textScalePercent };

function applyTextScale() {
  document.documentElement.style.setProperty('--text-scale', `${textScalePercent()}%`);
}

export function selectTextScale(percent: number) {
  if (!Number.isFinite(percent)) return;
  const { min, max } = textScaleRange;
  const next = Math.round(Math.min(max, Math.max(min, percent)));
  if (next === textScalePercent()) return;
  setTextScalePercent(next);
  writePreference(textScaleKey, next === 100 ? null : String(next / 100));
  applyTextScale();
}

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
  if (event.key === textScaleKey || event.key === null) {
    setTextScalePercent(readTextScalePercent());
    applyTextScale();
  }
});
applyFonts();
applyTextScale();
