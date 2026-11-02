import assert from 'node:assert/strict';
import { test } from 'node:test';
import { toolPart, toolPreview } from './test-helpers.js';

test('tool fixtures reject the removed messages field instead of translating it', () => {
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
