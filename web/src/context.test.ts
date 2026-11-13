import { describe, expect, it } from 'vite-plus/test';
import { contextLabel, contextPreview, contextTag, contextText } from './context';
import type { ContextUpdate } from './protocol';

describe('prompt context updates', () => {
  it('keeps section identity and verbatim content visible', () => {
    const update: ContextUpdate = {
      kind: 'section',
      source: 'profile',
      key: 'rules',
      text: 'First line\n<keep-verbatim> & second line',
    };
    expect({
      label: contextLabel(update),
      tag: contextTag(update),
      preview: contextPreview(update),
      text: contextText(update),
    }).toEqual({
      label: '提示词已更新',
      tag: '提示词',
      preview: 'profile/rules',
      text: update.text,
    });
  });

  it('distinguishes section revocation from an explicitly empty body', () => {
    const revoked: ContextUpdate = { kind: 'section', source: 'profile', key: 'rules', text: null };
    expect(contextPreview(revoked)).toBe('profile/rules · 已撤销');
    expect(contextText(revoked)).toBe('之前的提示词段落已撤销');
    expect(contextText({ ...revoked, text: '' })).toBe('');
  });

  it('displays the recorded environment rather than the browser environment', () => {
    const update: ContextUpdate = {
      kind: 'environment',
      environment: {
        cwd: '/historical/workspace',
        date: '2025-01-02',
        utc_offset: '-05:00',
        os: 'linux',
        arch: 'aarch64',
      },
    };
    expect(contextPreview(update)).toBe('/historical/workspace');
    expect(contextText(update)).toBe(
      '工作目录：/historical/workspace\n日期：2025-01-02\nUTC 偏移：-05:00\n系统：linux\n架构：aarch64',
    );
  });
});
