import { describe, expect, it, vi } from 'vite-plus/test';
import { createShortcuts, keybindings, shortcutKeys, shortcutLabel } from './shortcuts';

const key = (values: Partial<KeyboardEvent> = {}) =>
  ({
    key: 'b',
    code: 'KeyB',
    ctrlKey: true,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    ...values,
  }) as KeyboardEvent;

describe('shortcuts', () => {
  it('uses the active scoped action and keeps other regions on the global action', () => {
    const shortcuts = createShortcuts();
    const sidebar = vi.fn(),
      files = vi.fn(),
      git = vi.fn();
    let active = 'files';
    shortcuts.register({ command: 'toggleNavigation', scope: 'global', run: sidebar });
    shortcuts.register({
      command: 'toggleNavigation',
      scope: 'workspace',
      enabled: () => active === 'files',
      run: files,
    });
    shortcuts.register({
      command: 'toggleNavigation',
      scope: 'workspace',
      enabled: () => active === 'git',
      run: git,
    });
    shortcuts.run('toggleNavigation', 'workspace');
    active = 'git';
    shortcuts.run('toggleNavigation', 'workspace');
    shortcuts.run('toggleNavigation', 'conversation');
    shortcuts.run('toggleNavigation', 'terminal');
    expect(files).toHaveBeenCalledTimes(1);
    expect(git).toHaveBeenCalledTimes(1);
    expect(sidebar).toHaveBeenCalledTimes(2);
  });

  it('releases closed owners and falls back when the selected view has no tree', () => {
    const shortcuts = createShortcuts();
    const sidebar = vi.fn(),
      tree = vi.fn();
    const releaseGlobal = shortcuts.register({ command: 'toggleNavigation', scope: 'global', run: sidebar });
    const releaseTree = shortcuts.register({ command: 'toggleNavigation', scope: 'workspace', run: tree });
    releaseTree();
    expect(shortcuts.run('toggleNavigation', 'workspace')).toBe(true);
    expect(sidebar).toHaveBeenCalledOnce();
    expect(tree).not.toHaveBeenCalled();
    releaseGlobal();
    expect(shortcuts.run('toggleNavigation', 'workspace')).toBe(false);
  });

  it('changes dispatch and hints together from the shared binding definition', () => {
    const shortcuts = createShortcuts();
    const binding = keybindings.toggleNavigation[0];
    const previous = binding.key;
    try {
      binding.key = 'E';
      expect(shortcuts.match(key(), false)).toBeUndefined();
      expect(shortcuts.match(key({ key: 'e', code: 'KeyE' }), false)).toBe('toggleNavigation');
      expect(shortcutKeys('toggleNavigation', 0, false)).toEqual(['Ctrl', 'E']);
      expect(shortcutKeys('toggleNavigation', 0, true)).toEqual(['⌘', 'E']);
      expect(shortcutLabel('toggleNavigation')).toMatch(/E$/);
    } finally {
      binding.key = previous;
    }
  });

  it('matches primary modifiers on each platform and preserves explicit Ctrl terminal shortcuts', () => {
    const shortcuts = createShortcuts();
    expect(shortcuts.match(key(), false)).toBe('toggleNavigation');
    expect(shortcuts.match(key(), true)).toBeUndefined();
    expect(shortcuts.match(key({ ctrlKey: false, metaKey: true }), true)).toBe('toggleNavigation');
    expect(shortcuts.match(key({ metaKey: true }), false)).toBeUndefined();
    expect(shortcuts.match(key({ altKey: true }), false)).toBe('toggleWorkspace');
    expect(shortcuts.match(key({ shiftKey: true }), false)).toBeUndefined();
    expect(shortcuts.match(key({ key: '~', code: 'Backquote', shiftKey: true }), true)).toBe('newTerminal');
    expect(shortcuts.match(key({ key: '`', code: 'Backquote' }), true)).toBe('toggleTerminal');
    expect(shortcuts.match(key({ key: 'j' }), false)).toBe('toggleTerminal');
    expect(shortcutKeys('newTerminal', 0, true)).toEqual(['Ctrl', 'Shift', '`']);
    expect(shortcutKeys('newTerminal', 1, false)).toEqual(['Ctrl', 'Alt', 'T']);
  });

  it('ignores composing, repeated and already handled events and ordinary terminal input', () => {
    const shortcuts = createShortcuts();
    for (const event of [
      key({ isComposing: true }),
      key({ repeat: true }),
      key({ defaultPrevented: true }),
      key({ key: 'c' }),
      key({ ctrlKey: false }),
    ]) {
      expect(shortcuts.match(event, false)).toBeUndefined();
    }
    expect(shortcuts.run('newTerminal', 'terminal')).toBe(false);
  });
});
