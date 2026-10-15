import { beforeEach, expect, test } from 'vitest';
import {
  cachedViews,
  unread,
  observeView,
  markRead,
  ui,
  workspaces,
  saveWorkspace,
  pauseTailFollow,
  tailFollows,
} from './store';
import type { SessionView } from './types';

const view = (phase: SessionView['phase'], turn: string | null = null): SessionView => ({
  id: 'session',
  title: 'Test',
  phase,
  last_turn: turn,
  last_result: turn ? 'stopped' : null,
  queued_turns: 0,
  current_input: null,
  stats: {
    turns: 0,
    completed_tool_calls: 0,
    usage: { input_tokens: 0, output_tokens: 0, generation_ms: 0 },
  },
  context: null,
  activity: null,
  collaboration: null,
});
beforeEach(() => {
  cachedViews.clear();
  unread.clear();
  workspaces.clear();
  ui.following = true;
  ui.tailHoldUntil = 0;
});
test('opening historical completed sessions does not create unread notifications', () => {
  observeView(view('idle', 'old'));
  expect(unread.size).toBe(0);
});
test('background completion stays unread until the session is read', () => {
  observeView(view('running'));
  observeView(view('idle', 'finished'));
  expect(unread.has('session')).toBe(true);
  observeView(view('idle', 'finished'));
  expect(unread.has('session')).toBe(true);
  markRead('session');
  observeView(view('idle', 'finished'));
  expect(unread.size).toBe(0);
});
test('visible completion and compaction do not create unread messages', () => {
  observeView(view('running', 'previous'));
  observeView(view('idle', 'new'), true);
  expect(unread.size).toBe(0);
  observeView(view('compacting', 'new'));
  observeView(view('idle', 'new'));
  expect(unread.size).toBe(0);
});
test('new completion is detected even if a short run occurs between status polls', () => {
  observeView(view('idle', 'old'));
  observeView(view('idle', 'new'));
  expect(unread.has('session')).toBe(true);
});
test('a disclosure hold keeps the tail from reclaiming the viewport', () => {
  expect(tailFollows()).toBe(true);
  pauseTailFollow(500);
  expect(ui.following).toBe(false);
  expect(tailFollows()).toBe(false);
  ui.following = true;
  expect(tailFollows()).toBe(false);
  ui.tailHoldUntil = performance.now() - 1;
  expect(tailFollows()).toBe(true);
});
test('retained session pages preserve reading state and evict the least recently visited', () => {
  ui.draft = false;
  for (let index = 0; index < 4; index++) {
    ui.session = String(index);
    saveWorkspace();
  }
  ui.session = '0';
  ui.scrollTop = 245;
  ui.following = false;
  saveWorkspace();
  ui.session = '4';
  saveWorkspace();
  expect(workspaces.size).toBe(4);
  expect(workspaces.has('1')).toBe(false);
  expect(workspaces.get('0')).toMatchObject({ scrollTop: 245, following: false });
});
