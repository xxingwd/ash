import { createSignal } from 'solid-js';
import { drawer, openDrawer, setDrawer } from './overlays';

export type Side = 'left' | 'right';
const defaults = { left: 240, right: 360 };
const limits = { left: [200, 420], right: [280, 800] } as const;
function savedWidth(side: Side) {
  try {
    const value = Number(localStorage.getItem(`ash:width:${side}`));
    return value ? clampWidth(side, value) : defaults[side];
  } catch {
    return defaults[side];
  }
}
export function clampWidth(side: Side, value: number) {
  const [min, max] = limits[side];
  return Number.isFinite(value) ? Math.max(min, Math.min(max, value)) : defaults[side];
}
export const [widths, setWidths] = createSignal({ left: savedWidth('left'), right: savedWidth('right') });
export const [collapsed, setCollapsed] = createSignal({ left: false, right: false });
export function resizeSide(side: Side, value: number) {
  if (innerWidth <= (side === 'left' ? 700 : 1050)) return;
  const opposite = side === 'left' ? 'right' : 'left';
  const otherWidth =
    collapsed()[opposite] || (opposite === 'right' && innerWidth <= 1050) ? 0 : widths()[opposite];
  const width = clampWidth(side, Math.min(value, innerWidth - otherWidth - 360));
  setWidths((previous) => ({ ...previous, [side]: width }));
}
export function saveWidths() {
  try {
    for (const side of ['left', 'right'] as const)
      localStorage.setItem(`ash:width:${side}`, String(widths()[side]));
  } catch {
    /* Private browsing can disable storage. */
  }
}
export function resetWidth(side: Side) {
  resizeSide(side, defaults[side]);
  saveWidths();
}
export function toggleSide(side: Side) {
  if (innerWidth <= (side === 'left' ? 700 : 1050)) openDrawer(side === 'left' ? 'projects' : 'agents');
  else {
    setCollapsed((previous) => ({ ...previous, [side]: !previous[side] }));
    if (!collapsed()[side]) constrainWidths();
  }
}
export function resizePreview(width: number) {
  const next = Math.max(360, Math.min(800, width));
  setPreviewWidth(next);
}
export function savePreviewWidth() {
  try {
    localStorage.setItem('ash:width:board-preview', String(previewWidth()));
  } catch {
    /* Private browsing can disable storage. */
  }
}
function savedPreview() {
  try {
    const value = Number(localStorage.getItem('ash:width:board-preview'));
    return value ? Math.max(360, Math.min(800, value)) : 480;
  } catch {
    return 480;
  }
}
export const [previewWidth, setPreviewWidth] = createSignal(savedPreview());
export function constrainWidths() {
  resizeSide('left', widths().left);
  resizeSide('right', widths().right);
}
export function revealRight() {
  setCollapsed((previous) => ({ ...previous, right: false }));
  if (innerWidth <= 1050 && drawer() !== 'agents') setDrawer('agents');
  else if (innerWidth > 1050) constrainWidths();
}
