import { afterEach, expect, it, vi } from 'vite-plus/test';
import { createBot, deleteBot, listBots, setBotEnabled, updateBot } from './bot-management';

const config = { name: 'Fixture Bot', model: null, allowed_projects: ['project'], enabled: false };
afterEach(() => vi.unstubAllGlobals());

it('uses the Bot REST contract for list, creation, edit, pause and resume', async () => {
  const confirmed = { session: { id: 'bot' }, revision: '42', configuration: config };
  const fetch = vi
    .fn()
    .mockImplementation((path, request) =>
      Promise.resolve(
        Response.json(path === '/api/bots' && request.method === 'GET' ? { bots: [confirmed] } : confirmed),
      ),
    );
  vi.stubGlobal('fetch', fetch);
  const { signal } = new AbortController();
  await expect(listBots(signal)).resolves.toEqual({ bots: [confirmed] });
  await expect(createBot('bot', config, signal)).resolves.toEqual(confirmed);
  await updateBot('bot', config, '41', signal);
  await setBotEnabled('bot', false, signal);
  await setBotEnabled('bot', true, signal);
  expect(
    fetch.mock.calls.map(([path, { method, body, signal: seen }]) => [
      path,
      method,
      body && JSON.parse(body),
      seen,
    ]),
  ).toEqual([
    ['/api/bots', 'GET', undefined, signal],
    ['/api/bots', 'POST', { id: 'bot', config }, signal],
    ['/api/bots/bot', 'PUT', { config, expected_revision: 41 }, signal],
    ['/api/bots/bot/pause', 'POST', undefined, signal],
    ['/api/bots/bot/resume', 'POST', undefined, signal],
  ]);
});

it('rejects out-of-range revisions without fetching and leaves server conflicts actionable', async () => {
  const fetch = vi.fn().mockResolvedValue(Response.json({ error: 'stale revision' }, { status: 409 }));
  vi.stubGlobal('fetch', fetch);
  expect(() => updateBot('bot', config, '9007199254740993')).toThrow('无法安全提交');
  expect(fetch).not.toHaveBeenCalled();
  await expect(updateBot('bot', config, '41')).rejects.toMatchObject({
    status: 409,
    message: 'stale revision',
  });
});

it('sends one DELETE with the exact decimal revision, and does not retry a conflict', async () => {
  const fetch = vi
    .fn()
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ error: 'stale revision' }, { status: 409 }));
  vi.stubGlobal('fetch', fetch);
  const { signal } = new AbortController();
  await expect(deleteBot('bot', '9007199254740993', signal)).resolves.toBeNull();
  expect(fetch).toHaveBeenNthCalledWith(
    1,
    '/api/bots/bot?expected_revision=9007199254740993',
    expect.objectContaining({ method: 'DELETE', body: undefined, signal }),
  );
  await expect(deleteBot('bot', '41', signal)).rejects.toMatchObject({
    status: 409,
    message: 'stale revision',
  });
  expect(fetch).toHaveBeenCalledTimes(2);
});
