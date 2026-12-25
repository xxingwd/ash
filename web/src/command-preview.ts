import { createEffect, createSignal, onCleanup, type Accessor } from 'solid-js';

type Preview = { status: string; output: string; exit_code?: number; signal?: number };

function label(value: Preview) {
  switch (value.status) {
    case 'running':
      return '运行中';
    case 'exited':
      return '已退出 · ' + value.exit_code;
    case 'signaled':
      return '收到信号 · ' + value.signal;
    case 'cancelled':
      return '已关闭';
    case 'timed_out':
      return '已超时';
    default:
      throw new Error('无法识别命令状态');
  }
}

export function createCommandPreview(
  query: Accessor<{ session: string; item: string; active: boolean } | undefined>,
) {
  const [text, setText] = createSignal<string>();
  const [error, setError] = createSignal('');
  const [attempt, setAttempt] = createSignal(0);
  createEffect(() => {
    attempt();
    const request = query();
    setText(undefined);
    setError('');
    if (!request) return;
    const url =
      '/api/session/command?' +
      new URLSearchParams({
        session_id: request.session,
        item_id: request.item,
      });
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function read() {
      try {
        const response = await fetch(url, { signal: controller.signal, cache: 'no-store' });
        if (!response.ok) throw new Error('读取命令输出失败 (' + response.status + ')');
        const value: Preview | null = await response.json();
        if (controller.signal.aborted) return;
        if (value) {
          setText(label(value) + (value.output ? '\n' + value.output : ''));
          if (value.status !== 'running') return;
        } else if (!request?.active) {
          setText(undefined);
          return;
        }
        timer = setTimeout(read, 500);
      } catch (cause) {
        if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
      }
    }
    void read();
    onCleanup(() => {
      controller.abort();
      clearTimeout(timer);
    });
  });
  return { text, error, retry: () => setAttempt((n) => n + 1) };
}

export function yieldedCommand(result?: string) {
  if (!result) return false;
  try {
    return JSON.parse(result)?.status === 'running';
  } catch {
    // Custom tools may use the same display name with free-form output.
    return false;
  }
}
