import { afterEach, expect, it, vi } from 'vite-plus/test';
import { ApiError } from './api';
import { loadRun, loadSchedules, saveSchedule, type Schedule, type ScheduleConfig } from './schedules-api';

afterEach(() => vi.unstubAllGlobals());

const script: ScheduleConfig = {
  name: 'fixture',
  enabled: true,
  interval_seconds: 60,
  action: { kind: 'script', script: 'fixture only', notify: 'followup', timeout_seconds: 5 },
};
const existing: Schedule = {
  id: 'task/one',
  bot_id: 'bot/one',
  config: script,
  revision: 8,
  next_at: 100,
  running_at: null,
  last_run: null,
};

it('does not imply script confirmation and surfaces revision conflicts without retrying', async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response('{"error":"stale revision"}', { status: 409 }));
  vi.stubGlobal('fetch', fetcher);
  const signal = new AbortController().signal;
  await expect(
    saveSchedule('bot/one', { ...script, enabled: false }, existing, false, signal),
  ).rejects.toMatchObject({
    status: 409,
    message: 'stale revision',
  } satisfies Partial<ApiError>);
  expect(fetcher).toHaveBeenCalledTimes(1);
  const [url, init] = fetcher.mock.calls[0];
  expect(url).toBe('/api/bots/bot%2Fone/schedules/task%2Fone');
  expect(init.method).toBe('PUT');
  expect(init.headers).not.toHaveProperty('X-Ash-Confirm-Script');
  expect(JSON.parse(init.body)).toEqual({ config: { ...script, enabled: false }, expected_revision: 8 });
});

it('forwards each resource lifetime abort signal for lists and occurrence details', async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response('{}', { status: 200 }));
  vi.stubGlobal('fetch', fetcher);
  const first = new AbortController();
  const second = new AbortController();
  await loadSchedules('first/bot', first.signal);
  await loadRun('second/bot', 'task/one', 12345, second.signal);
  first.abort();
  expect(fetcher.mock.calls[0][0]).toBe('/api/bots/first%2Fbot/schedules');
  expect(fetcher.mock.calls[0][1].signal.aborted).toBe(true);
  expect(fetcher.mock.calls[1][0]).toBe('/api/bots/second%2Fbot/schedules/task%2Fone/runs/12345');
  expect(fetcher.mock.calls[1][1].signal.aborted).toBe(false);
});
