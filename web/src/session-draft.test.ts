import { expect, test } from 'vite-plus/test';
import { draftPayload, inputError, maxInputBytes, restoreInput } from './session-draft';
import type { Input } from './protocol';

test('limits complete inputs by decoded bytes and content slots', () => {
  const image = { kind: 'image', media_type: 'image/png', data: 'AA==' } as const;
  const text = '中'.repeat(40000);
  const rest = maxInputBytes - new TextEncoder().encode(text).length - image.media_type.length - 1;
  const content: Input['content'] = [{ kind: 'text', text: text + 'a'.repeat(rest) }, image];
  expect(inputError({ content })).toBeUndefined();
  expect(inputError({ content: [...content, { kind: 'text', text: 'a' }] })).toContain('8 MiB');
  expect(inputError({ content: Array.from({ length: 64 }, () => image) })).toBeUndefined();
  expect(inputError({ content: Array.from({ length: 65 }, () => image) })).toContain('64');
});

test('withdrawal restores editable file and image chips while retaining exact unedited content', () => {
  const original: Input = {
    content: [
      { kind: 'text', text: '文件：notes.txt\n第一行\n第二行' },
      { kind: 'text', text: 'Keep this text' },
      { kind: 'image', media_type: 'image/png', data: 'AA==' },
    ],
  };
  const draft = restoreInput(
    { text: '', attachments: [], mode: 'followup' },
    { input: original, mode: 'followup' },
  );
  expect(draft.text).toBe('Keep this text');
  expect(draft.attachments).toEqual([
    { kind: 'file', name: 'notes.txt', text: '第一行\n第二行' },
    original.content[2],
  ]);
  expect(draftPayload(draft)).toBe(original);
});
