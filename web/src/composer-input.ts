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

/** Keep Enter, Shift+Enter and IME handling identical in both composer owners. */
export function submitComposerOnEnter(event: KeyboardEvent & { currentTarget: HTMLTextAreaElement }) {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    event.currentTarget.form?.requestSubmit();
  }
}

export const composerImageType = (file: File) => {
  if (['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(file.type)) return file.type;
  const extension = file.name.split('.').pop()?.toLowerCase();
  return { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp' }[
    extension ?? ''
  ];
};

export function readComposerFile(file: File, mode: 'data' | 'text') {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = reader.result;
      if (typeof result !== 'string') {
        reject(new Error(`无法读取“${file.name}”。`));
        return;
      }
      resolve(mode === 'data' ? result.split(',')[1] : result);
    };
    reader.onerror = () => reject(new Error(`无法读取“${file.name}”。`));
    if (mode === 'data') reader.readAsDataURL(file);
    else reader.readAsText(file);
  });
}
