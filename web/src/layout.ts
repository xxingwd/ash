import { createSignal } from 'solid-js';
import { drawer, openDrawer, setDrawer } from './overlays';

export type Side = 'left' | 'right';
const defaults = { left: 240, right: 360 };
const minimum = { left: 200, right: 280 };
/** Largest share of the viewport each side panel may take. */
const maxShare = { left: 0.35, right: 0.5 };
function savedWidth(side: Side) {
  try {
    const value = Number(localStorage.getItem(`ash:width:${side}`));
    return value ? Math.max(minimum[side], value) : defaults[side];
  } catch {
    return defaults[side];
  }
}
export const minWidth = (side: Side) => minimum[side];
export function maxWidth(side: Side, viewport: number) {
  return Math.max(minimum[side], Math.round(viewport * maxShare[side]));
}
export function clampWidth(side: Side, value: number, viewport: number) {
  return Number.isFinite(value)
    ? Math.max(minimum[side], Math.min(maxWidth(side, viewport), value))
    : defaults[side];
}
/** Tracks the window so the resize handles report their current maximum. */
export const [viewport, setViewport] = createSignal(0);
export const [widths, setWidths] = createSignal({ left: savedWidth('left'), right: savedWidth('right') });
export const [collapsed, setCollapsed] = createSignal({ left: false, right: false });
export function resizeSide(side: Side, value: number) {
  if (innerWidth <= (side === 'left' ? 700 : 1050)) return;
  const opposite = side === 'left' ? 'right' : 'left';
  const otherWidth =
    collapsed()[opposite] || (opposite === 'right' && innerWidth <= 1050) ? 0 : widths()[opposite];
  const width = clampWidth(side, Math.min(value, innerWidth - otherWidth - 360), innerWidth);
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
export function constrainWidths() {
  setViewport(innerWidth);
  resizeSide('left', widths().left);
  resizeSide('right', widths().right);
}
export function revealRight() {
  setCollapsed((previous) => ({ ...previous, right: false }));
  if (innerWidth <= 1050 && drawer() !== 'agents') setDrawer('agents');
  else if (innerWidth > 1050) constrainWidths();
}
