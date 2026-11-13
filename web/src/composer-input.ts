import type { Input } from './protocol';

export type ComposerAttachment =
  | { kind: 'image'; media_type: string; data: string }
  | { kind: 'file'; name: string; text: string };

const fileMarker = '文件：';

function fileAttachment(text: string): Extract<ComposerAttachment, { kind: 'file' }> | undefined {
  if (!text.startsWith(fileMarker)) return;
  const split = text.indexOf('\n');
  if (split <= fileMarker.length) return;
  return { kind: 'file', name: text.slice(fileMarker.length, split), text: text.slice(split + 1) };
}

export function messageInput(message: string, attachments: readonly ComposerAttachment[]): Input {
  const content: Input['content'] = [];
  if (message.trim()) content.push({ kind: 'text', text: message });
  for (const attachment of attachments) {
    if (attachment.kind === 'file')
      content.push({ kind: 'text', text: `${fileMarker}${attachment.name}\n${attachment.text}` });
    else content.push({ kind: 'image', media_type: attachment.media_type, data: attachment.data });
  }
  return { content };
}

/** Inverse of messageInput. A typed message that itself uses the file marker is not distinguished. */
export function composerFromInput(input: Input): { message: string; attachments: ComposerAttachment[] } {
  const texts: string[] = [];
  const attachments: ComposerAttachment[] = [];
  for (const part of input.content) {
    if (part.kind === 'image') attachments.push(part);
    else {
      const file = fileAttachment(part.text);
      if (file) attachments.push(file);
      else texts.push(part.text);
    }
  }
  return { message: texts.join('\n'), attachments };
}
