type Binding = {
  key: string;
  modifier: 'primary' | 'ctrl';
  alt?: boolean;
  shift?: boolean;
  code?: string;
};

/** Application bindings and their hints share this single definition. */
export const keybindings = {
  commandPalette: [{ key: 'K', modifier: 'primary' }],
  settings: [{ key: ',', modifier: 'primary' }],
  toggleNavigation: [{ key: 'B', modifier: 'primary' }],
  toggleWorkspace: [{ key: 'B', modifier: 'primary', alt: true }],
  toggleTerminal: [
    { key: '`', modifier: 'ctrl', code: 'Backquote' },
    { key: 'J', modifier: 'primary' },
  ],
  newTerminal: [
    { key: '`', modifier: 'ctrl', shift: true, code: 'Backquote' },
    { key: 'T', modifier: 'ctrl', alt: true },
  ],
} satisfies Record<string, Binding[]>;

export type ShortcutCommand = keyof typeof keybindings;
export type ShortcutScope = 'global' | 'workspace' | 'conversation' | 'terminal';
type Shortcut = {
  command: ShortcutCommand;
  scope: ShortcutScope;
  enabled?: () => boolean;
  run: () => void;
};

export const isMac = /Mac|iPhone|iPad/.test(navigator.platform);
export function shortcutKeys(command: ShortcutCommand, alternative = 0, mac = isMac): string[] {
  const binding: Binding = keybindings[command][alternative];
  return [
    binding.modifier === 'primary' && mac ? '⌘' : 'Ctrl',
    ...(binding.alt ? ['Alt'] : []),
    ...(binding.shift ? ['Shift'] : []),
    binding.key,
  ];
}
export const shortcutLabel = (command: ShortcutCommand, alternative = 0) =>
  shortcutKeys(command, alternative).join('+');

function matches(event: KeyboardEvent, binding: Binding, mac: boolean) {
  const meta = binding.modifier === 'primary' && mac;
  return (
    event.metaKey === meta &&
    event.ctrlKey === !meta &&
    event.altKey === !!binding.alt &&
    event.shiftKey === !!binding.shift &&
    (event.key.toLowerCase() === binding.key.toLowerCase() || (!!binding.code && event.code === binding.code))
  );
}

/** Scoped actions override global actions; disabled or disposed owners cannot handle keys. */
export function createShortcuts() {
  const registrations = new Set<Shortcut>();
  return {
    register: (shortcut: Shortcut) => {
      registrations.add(shortcut);
      return () => registrations.delete(shortcut);
    },
    match(event: KeyboardEvent, mac = isMac): ShortcutCommand | undefined {
      if (event.defaultPrevented || event.isComposing || event.repeat) return;
      return (Object.keys(keybindings) as ShortcutCommand[]).find((command) =>
        keybindings[command].some((binding) => matches(event, binding, mac)),
      );
    },
    run(command: ShortcutCommand, scope: ShortcutScope) {
      const handlers = [...registrations];
      const available = (target: ShortcutScope) =>
        handlers.find(
          (handler) =>
            handler.command === command && handler.scope === target && (handler.enabled?.() ?? true),
        );
      const handler = available(scope) ?? available('global');
      if (!handler) return false;
      handler.run();
      return true;
    },
  };
}

export const shortcuts = createShortcuts();
export const registerShortcut = shortcuts.register;
