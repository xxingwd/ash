import { afterEach, expect, it, vi } from 'vite-plus/test';
import {
  deleteSchedule,
  loadRun,
  loadRuns,
  saveSchedule,
  type Schedule,
  type ScheduleConfig,
} from './schedules-api';

afterEach(() => vi.unstubAllGlobals());

it('sends explicit script confirmation and revision without changing the config envelope', async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response('{}', { status: 200 }));
  vi.stubGlobal('fetch', fetcher);
  const config: ScheduleConfig = {
    name: 'job',
    enabled: true,
    interval_seconds: 60,
    action: { kind: 'script', script: 'echo ok', timeout_seconds: null, notify: 'inject' },
  };
  const schedule: Schedule = {
    id: 'job/1',
    bot_id: 'bot/1',
    revision: 7,
    config,
    next_at: 0,
    running_at: null,
    last_run: null,
  };
  const signal = new AbortController().signal;
  await saveSchedule('bot/1', config, undefined, true, signal);
  expect(fetcher.mock.calls[0][0]).toBe('/api/bots/bot%2F1/schedules');
  expect(fetcher.mock.calls[0][1].headers['X-Ash-Confirm-Script']).toBe('true');
  expect(JSON.parse(fetcher.mock.calls[0][1].body)).toEqual(config);
  await saveSchedule('bot/1', config, schedule, true, signal);
  expect(fetcher.mock.calls[1][0]).toBe('/api/bots/bot%2F1/schedules/job%2F1');
  expect(JSON.parse(fetcher.mock.calls[1][1].body)).toEqual({ config, expected_revision: 7 });
  await deleteSchedule('bot/1', schedule, signal);
  expect(fetcher.mock.calls[2][0]).toBe('/api/bots/bot%2F1/schedules/job%2F1?expected_revision=7');
});

it('uses scheduled timestamps as history cursors and loads output only on detail', async () => {
  const fetcher = vi.fn().mockResolvedValue(new Response('{}', { status: 200 }));
  vi.stubGlobal('fetch', fetcher);
  const signal = new AbortController().signal;
  await loadRuns('bot', 'id', null, signal);
  await loadRuns('bot', 'id', 123, signal);
  await loadRun('bot', 'id', 123, signal);
  expect(fetcher.mock.calls.map((call) => call[0])).toEqual([
    '/api/bots/bot/schedules/id/runs',
    '/api/bots/bot/schedules/id/runs?before=123',
    '/api/bots/bot/schedules/id/runs/123',
  ]);
});
