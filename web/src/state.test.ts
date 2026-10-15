import type { SessionInput, Step, Turn, SessionEvent } from './types';
import { test } from 'vitest';
import assert from 'node:assert/strict';
import { createTranscript, applyBaseline, applySessionEvent, messageFacts } from './state';

const input = (text: string): SessionInput => ({ source: 'user', input: { content: [{ Text: text }] } });
const step = (text: string): Step => ({ items: [{ Text: text }] });
const turn = (id: string, text: string): Turn => ({
  id,
  input: input(text),
  steps: [step('answer')],
  result: { Stopped: 'EndTurn' },
});

test('a retry clears uncommitted previews while retaining committed steps', () => {
  const state = createTranscript();
  applySessionEvent(state, { kind: 'started', turn_id: 'a', input: input('inspect') });
  applySessionEvent(state, { kind: 'step_committed', turn_id: 'a', index: 0, step: step('kept') });
  applySessionEvent(state, { kind: 'text', turn_id: 'a', text: 'discarded' });
  applySessionEvent(state, { kind: 'thought', turn_id: 'a', text: 'discarded reasoning' });
  applySessionEvent(state, { kind: 'retrying', turn_id: 'a' });
  assert.deepEqual(state.active!.steps, [step('kept')]);
  assert.equal(state.active!.text, '');
  assert.equal(state.active!.thought, '');
  assert.equal(state.active!.preview, null);
});

test('thinking ends when text or a tool starts, independently of retained reasoning', () => {
  const state = createTranscript();
  applySessionEvent(state, { kind: 'started', turn_id: 'a', input: input('inspect') });
  applySessionEvent(state, { kind: 'thought', turn_id: 'a', text: 'reasoning' });
  assert.equal(state.active!.preview, 'thought');
  applySessionEvent(state, { kind: 'text', turn_id: 'a', text: 'answer' });
  assert.equal(state.active!.preview, 'text');
  assert.equal(state.active!.thought, 'reasoning');
  applySessionEvent(state, { kind: 'thought', turn_id: 'a', text: 'more' });
  applySessionEvent(state, { kind: 'tool_started', turn_id: 'a', id: 't', name: 'read', arguments: {} });
  assert.equal(state.active!.preview, 'tool');
  applySessionEvent(state, { kind: 'step_committed', turn_id: 'a', index: 0, step: step('answer') });
  assert.equal(state.active!.preview, null);
});

test("duplicate commits do not repeat output or erase the next step's preview", () => {
  const state = createTranscript();
  applySessionEvent(state, { kind: 'started', turn_id: 'a', input: input('inspect') });
  const committed: SessionEvent = { kind: 'step_committed', turn_id: 'a', index: 0, step: step('kept') };
  applySessionEvent(state, committed);
  applySessionEvent(state, { kind: 'text', turn_id: 'a', text: 'next' });
  applySessionEvent(state, committed);
  assert.equal(state.active!.steps.length, 1);
  assert.equal(state.active!.text, 'next');
});

test('a reconnect replaces history and restores the active input and committed steps', () => {
  const state = createTranscript();
  state.turns = [turn('old', 'old')];
  applyBaseline(state, {
    turns: [turn('saved', 'saved')],
    summary: 'checkpoint',
    active: { input: { id: 'running', input: input('in progress') }, steps: [step('already committed')] },
  });
  assert.equal(state.turns[0].id, 'saved');
  assert.equal(state.active!.id, 'running');
  applySessionEvent(state, { kind: 'text', turn_id: 'old', text: 'stale' });
  assert.equal(state.active!.text, '');
  assert.deepEqual(state.active!.steps, [step('already committed')]);
});

test('finished turns replace previews and are not duplicated', () => {
  const state = createTranscript();
  applySessionEvent(state, { kind: 'started', turn_id: 'a', input: input('inspect') });
  applySessionEvent(state, { kind: 'text', turn_id: 'a', text: 'preview' });
  const finished: SessionEvent = { kind: 'finished', turn: turn('a', 'inspect'), summary: null };
  applySessionEvent(state, finished);
  applySessionEvent(state, finished);
  assert.equal(state.active, null);
  assert.equal(state.turns.length, 1);
  assert.deepEqual(state.turns[0].steps, [step('answer')]);
});

test('automatic compaction keeps the checkpoint and the new turn', () => {
  const state = createTranscript();
  state.turns = [turn('old', 'old')];
  applySessionEvent(state, { kind: 'finished', turn: turn('new', 'new'), summary: 'summarized old history' });
  assert.equal(state.summary, 'summarized old history');
  assert.deepEqual(
    state.turns.map((turn) => turn.id),
    ['new'],
  );
});

test('consumed agent messages come only from committed tool output', () => {
  const state = createTranscript();
  state.turns = [turn('a', 'inspect')];
  const message: SessionInput = {
    source: 'agent',
    sender: { name: 'Reviewer', session_id: 'child' },
    input: { content: [{ Text: 'review result' }] },
  };
  state.turns[0].steps.push({
    items: [
      {
        ToolCall: {
          id: 'tool',
          name: 'wait_agent',
          arguments: {},
          result: { Ok: { text: 'received', messages: [message] } },
        },
      },
    ],
  });
  const facts = messageFacts(state);
  assert.equal(facts.length, 2);
  assert.equal(facts[1].status, '已消费');
  assert.equal(facts[1].tool, 'wait_agent');
  assert.equal(facts[1].message.source, 'agent');
  if (facts[1].message.source === 'agent') assert.equal(facts[1].message.sender.name, 'Reviewer');
});
