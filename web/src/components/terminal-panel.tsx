import { useWorkspace } from '../workspace-context';
import { Button } from '@kobalte/core/button';
import { createSignal, createEffect, createMemo, onCleanup, onMount, Show } from 'solid-js';
import type { Terminal } from '@xterm/xterm';
import type { FitAddon } from '@xterm/addon-fit';
import { inspect } from '../inspector';
import { Spinner } from './icon';
import '@xterm/xterm/css/xterm.css';

export function TerminalPanel(props: {
  projectId: string;
  terminalId: string;
  autoStart?: boolean;
  focusRequest?: number;
  onExit: () => void;
}) {
  const workspace = useWorkspace();
  let host!: HTMLDivElement;
  let terminal: Terminal | undefined, fit: FitAddon | undefined, socket: WebSocket | undefined;
  let disposed = false,
    observer: ResizeObserver | undefined,
    themeObserver: MutationObserver | undefined,
    frame = 0;
  const [status, setStatus] = createSignal<'idle' | 'connecting' | 'connected' | 'error'>('idle');
  const [error, setError] = createSignal('');
  const focusRequest = createMemo(() => props.focusRequest);
  const fitTerminal = () => {
    const element = terminal?.element;
    const screen = element?.querySelector<HTMLElement>('.xterm-screen');
    if (!terminal || !element || !screen || !fit) return;
    // Always measure from the minimum inset, never from the previous remainder.
    element.style.removeProperty('padding');
    const inset = parseFloat(getComputedStyle(element).paddingTop);
    const proposed = fit.proposeDimensions();
    if (!proposed) return;
    const cellWidth = screen.getBoundingClientRect().width / terminal.cols;
    if (cellWidth <= 0) return;
    // xterm 6 overlays its scrollbar; FitAddon still reserves a scrollbar gutter.
    const cols = Math.min(500, Math.max(2, Math.floor((host.clientWidth - inset * 2) / cellWidth)));
    const rows = Math.min(200, proposed.rows);
    if (terminal.cols !== cols || terminal.rows !== rows) terminal.resize(cols, rows);
    const bounds = screen.getBoundingClientRect();
    const horizontal = Math.max(inset, (host.clientWidth - bounds.width) / 2);
    const vertical = Math.max(inset, (host.clientHeight - bounds.height) / 2);
    element.style.padding = `${vertical}px ${horizontal}px`;
  };
  const resize = () => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      if (disposed || !host.clientWidth || !host.clientHeight) return;
      fitTerminal();
      if (terminal && socket?.readyState === WebSocket.OPEN)
        socket.send(
          JSON.stringify({
            type: 'resize',
            cols: Math.min(500, terminal.cols),
            rows: Math.min(200, terminal.rows),
          }),
        );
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
  async function start() {
    if (status() === 'connecting' || status() === 'connected') return;
    socket?.close();
    socket = undefined;
    setStatus('connecting');
    setError('');
    try {
      if (!terminal) {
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
          scrollback: 5000,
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
        terminal.onData((value) => {
          const bytes = new TextEncoder().encode(value);
          if (socket?.readyState === WebSocket.OPEN)
            for (let offset = 0; offset < bytes.length; offset += 16384)
              socket.send(bytes.subarray(offset, offset + 16384));
        });
        terminal.onBinary((value) => {
          if (socket?.readyState === WebSocket.OPEN)
            socket.send(Uint8Array.from(value, (char) => char.charCodeAt(0)));
        });
        observer = new ResizeObserver(resize);
        observer.observe(host);
        const screen = terminal.element?.querySelector('.xterm-screen');
        if (screen) observer.observe(screen);
        themeObserver = new MutationObserver(theme);
        themeObserver.observe(document.documentElement, {
          attributes: true,
          attributeFilter: ['data-theme'],
        });
      } else {
        terminal.reset();
      }
      const url = new URL('/api/workspace/terminal', location.href);
      url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
      url.searchParams.set('project_id', props.projectId);
      url.searchParams.set('terminal_id', props.terminalId);
      const connection = new WebSocket(url);
      socket = connection;
      connection.binaryType = 'arraybuffer';
      connection.onopen = () => {
        if (disposed || socket !== connection) {
          connection.close();
          return;
        }
        setStatus('connected');
        resize();
        if (focusRequest()) terminal?.focus();
      };
      connection.onmessage = (event) => {
        if (disposed || socket !== connection) return;
        if (event.data instanceof ArrayBuffer) terminal?.write(new Uint8Array(event.data));
        else {
          try {
            const message = JSON.parse(event.data);
            if (message.type === 'exit') props.onExit();
            else if (message.type === 'error') {
              setError(message.message);
              setStatus('error');
            }
          } catch {
            setError('终端返回了无法识别的消息');
            setStatus('error');
          }
        }
      };
      connection.onerror = () => {
        if (disposed || socket !== connection) return;
        setError('无法连接终端，请检查服务后重试。');
        setStatus('error');
      };
      connection.onclose = () => {
        if (disposed || socket !== connection || status() === 'error') return;
        setError('终端连接已断开，请重试。');
        setStatus('error');
      };
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
      setStatus('error');
    }
  }
  onMount(() => {
    if (props.autoStart) void start();
    const media = matchMedia('(prefers-color-scheme: dark)');
    media.addEventListener('change', theme);
    onCleanup(() => media.removeEventListener('change', theme));
    window.addEventListener('ash-font-change', updateFont);
    onCleanup(() => window.removeEventListener('ash-font-change', updateFont));
  });
  createEffect(() => {
    if (focusRequest() && terminal) {
      resize();
      terminal.focus();
    }
  });
  onCleanup(() => {
    disposed = true;
    cancelAnimationFrame(frame);
    observer?.disconnect();
    themeObserver?.disconnect();
    socket?.close();
    terminal?.dispose();
  });
  return (
    <div class="resource-pane terminal-pane" data-status={status()} aria-busy={status() === 'connecting'}>
      <div class="terminal-host" ref={host} classList={{ 'terminal-inactive': status() === 'idle' }} />
      <Show when={status() === 'connecting'}>
        <p class="terminal-connecting" role="status">
          <Spinner /> 正在连接终端…
        </p>
      </Show>
      <Show when={status() === 'idle' || status() === 'error'}>
        <div class="terminal-notice" classList={{ 'terminal-error': status() === 'error' }}>
          <span role={status() === 'error' ? 'alert' : 'status'}>{error() || '终端未启动'}</span>
          <Button class="terminal-reconnect" onClick={start}>
            {status() === 'idle' ? '启动终端' : '重新连接'}
          </Button>
        </div>
      </Show>
    </div>
  );
}
