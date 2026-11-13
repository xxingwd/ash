import assert from 'node:assert/strict';
import { test } from 'node:test';
import { makeMessage, toolPart, toolPreview } from './test-helpers.js';

void test('tool fixtures reject the removed messages field instead of translating it', () => {
  const tool = {
    id: 'tool',
    name: 'bash',
    input: { command: 'pwd' },
    preview: toolPreview('pwd'),
    result: { kind: 'ok', text: 'done', attachments: [] },
  };
  assert.equal(toolPart(tool).body.progress.result.success, true);
  assert.throws(() => toolPart({ ...tool, result: { ...tool.result, messages: [] } }), /legacy messages/);
});

void test('message fixtures reject execution changes while tool line changes remain valid', () => {
  assert.throws(() => makeMessage('m', 's', [], { changes: null }), /legacy execution changes/);
  assert.deepEqual(toolPreview('edit', null, { additions: 2, deletions: 1 }).changes, {
    additions: 2,
    deletions: 1,
  });
});
