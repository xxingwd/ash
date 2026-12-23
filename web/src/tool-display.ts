import type { Json, MessageContentView, ToolResource } from './protocol';
import type { SessionTool } from './session-wire';

/** Item detail results use Rust's externally tagged Result, not the old tool-result DTO. */
export function toolResult(value: Json): {
  text: string;
  failed: boolean;
  attachments: MessageContentView[];
} {
  const record = (value: Json) =>
    value !== null && typeof value === 'object' && !Array.isArray(value) ? value : undefined;
  const result = record(value);
  if (typeof result?.Err === 'string') return { text: result.Err, failed: true, attachments: [] };
  const output = result && record(result.Ok);
  if (!output) return { text: JSON.stringify(value, null, 2), failed: false, attachments: [] };
  const attachments: MessageContentView[] = [];
  if (Array.isArray(output.attachments))
    output.attachments.forEach((attachment, index) => {
      const content = record(attachment);
      if (typeof content?.Text === 'string')
        attachments.push({ kind: 'text', text: content.Text, truncated: false });
      const image = content && record(content.Image);
      if (typeof image?.media_type === 'string')
        attachments.push({ kind: 'image', content_index: index, media_type: image.media_type, alt: null });
    });
  return { text: typeof output.text === 'string' ? output.text : '', failed: false, attachments };
}

export function toolResourceText(value: ToolResource | null, directory?: string): string {
  if (!value) return '';
  switch (value.kind) {
    case 'file': {
      const path = displayPath(value.path, directory);
      if (value.limit) return `${path}:${value.line ?? 1}–${(value.line ?? 1) + value.limit - 1}`;
      return value.line ? `${path}:${value.line}` : path;
    }
    case 'edit':
      return displayPath(value.path, directory);
    case 'url':
      return displayUrl(value.url);
    case 'session':
      return value.session_id;
  }
}

export function toolDescription(
  { name, preview }: Pick<SessionTool, 'name' | 'preview'>,
  directory?: string,
) {
  if (preview === name) return '';
  switch (name) {
    case 'read':
    case 'edit':
    case 'write':
      return displayPath(preview, directory);
    case 'webfetch':
      return displayUrl(preview);
    default:
      return preview;
  }
}

/** Format snake_case tool names for display without changing their identifiers. */
export function displayToolName(name: string) {
  return name
    .split('_')
    .filter(Boolean)
    .map((word) => word.charAt(0).toUpperCase() + word.slice(1))
    .join(' ');
}

/** Shorten paths inside the working directory; keep outside paths absolute. Display only. */
export function displayPath(path: string, directory?: string) {
  if (!path || !directory?.startsWith('/')) return path;
  const normalize = (absolute: string) => {
    const parts: string[] = [];
    for (const part of absolute.split('/')) {
      if (part === '..') parts.pop();
      else if (part && part !== '.') parts.push(part);
    }
    return `/${parts.join('/')}`;
  };
  const root = normalize(directory);
  const full = normalize(path.startsWith('/') ? path : `${root}/${path}`);
  const prefix = root === '/' ? root : `${root}/`;
  return full === root ? '.' : full.startsWith(prefix) ? full.slice(prefix.length) : full;
}

/** Decode UTF-8 text for display while retaining URL separators and ASCII escapes. */
export function displayUrl(url: string) {
  return url.replace(/(?:%[89a-f][0-9a-f])+/gi, (encoded) => {
    try {
      return decodeURIComponent(encoded);
    } catch {
      return encoded;
    }
  });
}
