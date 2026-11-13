import { describe, expect, it } from 'vite-plus/test';
import { keyboardFrame } from './viewport';

describe('keyboard frame', () => {
  it('ignores browser chrome and a viewport that shrank without editing', () => {
    expect(keyboardFrame({ full: 800, height: 700, offset: 0, editing: true, wasOpen: false })).toEqual({
      open: false,
    });
    expect(keyboardFrame({ full: 800, height: 420, offset: 0, editing: false, wasOpen: false })).toEqual({
      open: false,
    });
  });

  it('uses only the visible area above an open keyboard', () => {
    expect(keyboardFrame({ full: 812, height: 430, offset: 28, editing: true, wasOpen: false })).toEqual({
      open: true,
      height: 430,
      offset: 28,
    });
  });

  it('retains the keyboard frame after focus moves to an action', () => {
    expect(keyboardFrame({ full: 812, height: 430, offset: 28, editing: false, wasOpen: true })).toEqual({
      open: true,
      height: 430,
      offset: 28,
    });
  });

  it('clears the keyboard frame when the viewport recovers even if editing continues', () => {
    for (const editing of [false, true]) {
      expect(keyboardFrame({ full: 812, height: 800, offset: 0, editing, wasOpen: true })).toEqual({
        open: false,
      });
    }
  });
});
