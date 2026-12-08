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

function readTextScale() {
  const scale = Number(readPreference(textScaleKey));
  return scale >= textScaleRange.min / 100 && scale <= textScaleRange.max / 100 ? scale : 1;
}

const [textScale, setTextScale] = createSignal(readTextScale());
export const textScalePercent = () => Math.round(textScale() * 1000) / 10;

function applyTextScale() {
  document.documentElement.style.setProperty('--text-scale', `${textScalePercent()}%`);
}

export function selectTextScale(percent: number) {
  if (!Number.isFinite(percent)) return;
  const { min, max } = textScaleRange;
  const scale = Math.round(Math.min(max, Math.max(min, percent)) * 10) / 1000;
  if (scale === textScale()) return;
  setTextScale(scale);
  writePreference(textScaleKey, scale === 1 ? null : String(scale));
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
    setTextScale(readTextScale());
    applyTextScale();
  }
});
applyFonts();
applyTextScale();
