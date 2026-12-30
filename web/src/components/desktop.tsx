import { Button } from '@kobalte/core/button';
import { Channel, invoke, isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { ArrowDownToLine, Copy, Minus, Square, X } from 'lucide-solid';
import { createSignal, onCleanup, onMount, Show } from 'solid-js';
import { toast } from './feedback';
import { IconButton } from './icon-button';

type Update = { phase: 'hidden' | 'available' | 'ready' } | { phase: 'downloading'; label: string };
const [update, setUpdate] = createSignal<Update>({ phase: 'hidden' });

function failed(error: unknown) {
  toast(`桌面操作失败：${String(error)}`);
}

export function WindowControls() {
  if (!isTauri()) return null;
  const app = getCurrentWindow();
  const [maximized, setMaximized] = createSignal(false);
  const resize = () => void app.isMaximized().then(setMaximized).catch(failed);
  onMount(() => {
    const updates = new Channel<Update>(setUpdate);
    void invoke('desktop_ready', { updates }).catch(failed);
    resize();
    window.addEventListener('resize', resize);
    onCleanup(() => window.removeEventListener('resize', resize));
  });
  return (
    <div class="window-controls" role="group" aria-label="窗口操作">
      <IconButton aria-label="最小化" onClick={() => void app.minimize().catch(failed)}>
        <Minus />
      </IconButton>
      <IconButton
        aria-label={maximized() ? '还原' : '最大化'}
        onClick={() => void app.toggleMaximize().catch(failed)}
      >
        <Show when={maximized()} fallback={<Square />}>
          <Copy />
        </Show>
      </IconButton>
      <IconButton aria-label="关闭窗口" onClick={() => void app.close().catch(failed)}>
        <X />
      </IconButton>
    </div>
  );
}

export function DesktopUpdate() {
  const label = () => {
    const state = update();
    if (state.phase === 'downloading') return state.label;
    return state.phase === 'ready' ? '重启更新' : '更新';
  };
  return (
    <Show when={update().phase !== 'hidden'}>
      <Button
        class="desktop-update"
        type="button"
        disabled={update().phase === 'downloading'}
        onClick={() => void invoke('request_update').catch(failed)}
      >
        <ArrowDownToLine aria-hidden="true" />
        {label()}
      </Button>
    </Show>
  );
}
