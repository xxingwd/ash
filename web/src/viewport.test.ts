import { describe, expect, it } from 'vitest';
import { keyboardFrame } from './viewport';

describe('keyboard frame', () => {
  it('ignores browser chrome and an unfocused field', () => {
    expect(keyboardFrame({ full: 800, height: 700, offset: 0, editing: true })).toEqual({ open: false });
    expect(keyboardFrame({ full: 800, height: 420, offset: 0, editing: false })).toEqual({ open: false });
  });

  it('uses only the visible area above an open keyboard', () => {
    expect(keyboardFrame({ full: 812, height: 430, offset: 28, editing: true })).toEqual({
      open: true,
      height: 430,
      offset: 28,
    });
  });
});
