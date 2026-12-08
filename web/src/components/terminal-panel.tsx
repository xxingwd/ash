import { createDelayedLoading } from '../delayed-loading';
import { useWorkspace } from '../workspace-context';
import { Button } from '@kobalte/core/button';
import { createEffect, onCleanup, onMount, Show, untrack } from 'solid-js';
import type { Terminal } from '@xterm/xterm';
import type { FitAddon } from '@xterm/addon-fit';
import { createTerminalConnection } from '../terminal-connection';
import { inspect } from '../inspector';
import { Spinner } from './icon';
import '@xterm/xterm/css/xterm.css';

type PanelStatus = 'idle' | 'connecting' | 'connected' | 'error';

export function TerminalPanel(props: {
  projectId: string;
  terminalId: string;
  visible: boolean;
  focusRequest: number;
  onDetached: () => void;
}) {
  const workspace = useWorkspace();
  let host!: HTMLDivElement;
  let terminal: Terminal | undefined,
    fit: FitAddon | undefined,
    observer: ResizeObserver | undefined,
    themeObserver: MutationObserver | undefined,
    frame = 0,
    disposed = false,
    focusPending = false;
  let focused: Element | null = null;
  let initialization: Promise<void> | undefined;
  const measureTerminal = () => {
    const element = terminal?.element;
    const screen = element?.querySelector<HTMLElement>('.xterm-screen');
    if (!terminal || !element || !screen || !fit || !host.clientWidth || !host.clientHeight) return;
    // Read the stylesheet inset, not the centering remainder from the last layout.
    element.style.removeProperty('padding');
    const inset = parseFloat(getComputedStyle(element).paddingTop);
    const proposed = fit.proposeDimensions();
    const bounds = screen.getBoundingClientRect();
    const cellWidth = bounds.width / terminal.cols;
    const horizontal = Math.max(inset, (host.clientWidth - bounds.width) / 2);
    const vertical = Math.max(inset, (host.clientHeight - bounds.height) / 2);
    element.style.padding = `${vertical}px ${horizontal}px`;
    if (!proposed || cellWidth <= 0) return;
    // xterm 6 overlays its scrollbar; FitAddon still reserves a scrollbar gutter.
    return {
      cols: Math.min(500, Math.max(2, Math.floor((host.clientWidth - inset * 2) / cellWidth))),
      rows: Math.min(200, Math.max(1, proposed.rows)),
    };
  };
  async function initialize() {
    const [{ Terminal }, { FitAddon }, { WebLinksAddon }] = await Promise.all([
      import('@xterm/xterm'),
      import('@xterm/addon-fit'),
      import('@xterm/addon-web-links'),
    ]);
    await document.fonts.load(`13px ${getComputedStyle(host).getPropertyValue('--font-code')}`);
    if (disposed) return;
    terminal = new Terminal({
      fontSize: 13,
      fontFamily: getComputedStyle(host).getPropertyValue('--font-code'),
      scrollback: 1000,
      cursorBlink: true,
      allowProposedApi: false,
    });
    fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.loadAddon(
      new WebLinksAddon((event, url) => {
        event.preventDefault();
        inspect(workspace(), { kind: 'url', url });
      }),
    );
    terminal.open(host);
    void enableWebgl();
    theme();
    terminal.onData((value) => connection.write(new TextEncoder().encode(value)));
    terminal.onBinary((value) => connection.write(Uint8Array.from(value, (char) => char.charCodeAt(0))));
    observer = new ResizeObserver(resize);
    observer.observe(host);
    const screen = terminal.element?.querySelector('.xterm-screen');
    if (screen) observer.observe(screen);
    themeObserver = new MutationObserver(theme);
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });
  }
  const connection = createTerminalConnection({
    identity: { project_id: props.projectId, terminal_id: props.terminalId },
    initialize: () =>
      (initialization ??= initialize().catch((cause) => {
        initialization = undefined;
        throw cause;
      })),
    proposedSize: measureTerminal,
    applySize: ({ cols, rows }) => {
      // An empty write orders the resize between the preceding and following VT bytes.
      terminal?.write('', () => {
        if (disposed || !terminal) return;
        terminal.resize(cols, rows);
        measureTerminal();
      });
    },
    output: (bytes, consumed) => {
      if (terminal) terminal.write(bytes, consumed);
      else consumed();
    },
    connecting: () => {
      focused = document.activeElement;
    },
    ready: () => {
      if (focusPending && document.activeElement === focused) terminal?.focus();
      focusPending = false;
    },
    detached: () => props.onDetached(),
  });
  const status = (): PanelStatus => {
    const state = connection.state();
    return state.kind === 'disconnected' ? 'idle' : state.kind;
  };
  const connecting = createDelayedLoading(() => status() === 'connecting');
  const error = () => {
    const state = connection.state();
    return state.kind === 'error' ? state.message : '';
  };
  const resize = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      if (disposed || !host.clientWidth || !host.clientHeight) return;
      connection.resize();
    });
  };
  const enableWebgl = async () => {
    try {
      const { WebglAddon } = await import('@xterm/addon-webgl');
      if (disposed || !terminal) return;
      const addon = new WebglAddon();
      addon.onContextLoss(() => {
        addon.dispose();
        resize();
      });
      try {
        terminal.loadAddon(addon);
      } catch (cause) {
        addon.dispose();
        throw cause;
      }
      resize();
    } catch (cause) {
      console.warn('Unable to enable the terminal WebGL renderer', cause);
    }
  };
  const theme = () => {
    if (!terminal) return;
    // Resolve light-dark() through computed colors, including the user's system preference.
    const colors = getComputedStyle(host);
    terminal.options.theme = {
      background: colors.backgroundColor,
      foreground: colors.color,
      cursor: colors.color,
      selectionBackground: 'rgba(128,128,144,0.3)',
    };
  };
  const updateFont = async () => {
    if (!terminal) return;
    const family = getComputedStyle(host).getPropertyValue('--font-code');
    await document.fonts.load(`13px ${family}`);
    if (disposed || !terminal || family !== getComputedStyle(host).getPropertyValue('--font-code')) return;
    terminal.options.fontFamily = family;
    resize();
  };
  createEffect(() => {
    if (props.visible) untrack(connection.connect);
    else {
      focusPending = false;
      untrack(connection.disconnect);
    }
  });
  onMount(() => {
    const media = matchMedia('(prefers-color-scheme: dark)');
    media.addEventListener('change', theme);
    onCleanup(() => media.removeEventListener('change', theme));
    window.addEventListener('ash-font-change', updateFont);
    onCleanup(() => window.removeEventListener('ash-font-change', updateFont));
  });
  createEffect(() => {
    const request = props.focusRequest;
    if (!request || !props.visible) return;
    if (terminal) {
      resize();
      terminal.focus();
    } else focusPending = true;
  });
  onCleanup(() => {
    disposed = true;
    connection.disconnect();
    cancelAnimationFrame(frame);
    observer?.disconnect();
    themeObserver?.disconnect();
    terminal?.dispose();
  });
  return (
    <div class="resource-pane terminal-pane" data-status={status()} aria-busy={status() === 'connecting'}>
      <div class="terminal-host" ref={host} classList={{ 'terminal-inactive': status() === 'idle' }} />
      <Show when={connecting()}>
        <p class="terminal-connecting" role="status">
          <Spinner /> 正在连接终端…
        </p>
      </Show>
      <Show when={status() === 'idle' || status() === 'error'}>
        <div class="terminal-notice" classList={{ 'terminal-error': status() === 'error' }}>
          <span role={status() === 'error' ? 'alert' : 'status'}>{error() || '终端未启动'}</span>
          <Button
            class="terminal-reconnect"
            onClick={() => {
              focusPending = true;
              connection.connect();
            }}
          >
            {status() === 'idle' ? '启动终端' : '重新连接'}
          </Button>
        </div>
      </Show>
    </div>
  );
}
