import { afterEach, describe, expect, it, vi } from 'vite-plus/test';
import { fileUrl, readFile } from './workspace-api';

const target = { kind: 'file' as const, directory: '/project 中文', path: 'src/空 格.txt' };
const limit = 2 * 1024 * 1024;
afterEach(() => vi.unstubAllGlobals());

function response(body: BodyInit, headers: HeadersInit = {}) {
  vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response(body, { headers })));
}
const read = () => readFile(target, new AbortController().signal);

describe('raw workspace files', () => {
  it('shares escaped preview and native download URLs', () => {
    const preview = new URL(fileUrl(target.directory, target.path), 'http://localhost');
    const download = new URL(fileUrl(target.directory, target.path, true), 'http://localhost');
    expect(preview.searchParams.get('directory')).toBe(target.directory);
    expect(preview.searchParams.get('path')).toBe(target.path);
    expect(preview.searchParams.has('download')).toBe(false);
    expect(download.searchParams.get('download')).toBe('1');
  });
  it('decodes raw UTF-8 including empty files without a JSON wrapper', async () => {
    response('原始\n正文');
    expect(await read()).toEqual({ path: target.path, text: '原始\n正文', image: null, binary: false });
    response('');
    expect((await read()).text).toBe('');
  });
  it.each([new Uint8Array([97, 0, 98]), new Uint8Array([0xff, 0xfe])])(
    'marks unsupported binary bytes as downloadable rather than decoding replacements',
    async (bytes) => {
      response(bytes);
      expect(await read()).toMatchObject({ text: null, image: null, binary: true });
    },
  );
  it('aborts declared oversized previews before reading their body', async () => {
    response('small body', { 'Content-Length': String(limit + 1) });
    await expect(read()).rejects.toThrow('2 MiB');
    const options = vi.mocked(fetch).mock.calls[0]![1]!;
    expect(options.signal?.aborted).toBe(true);
  });
  it('cancels actual oversized streams even if their declared length is absent or misleading', async () => {
    for (const headers of [new Headers(), new Headers({ 'Content-Length': '1' })]) {
      const cancel = vi.fn();
      let reads = 0;
      const stream = new ReadableStream<Uint8Array>({
        pull(controller) {
          reads++;
          controller.enqueue(new Uint8Array(limit / 2 + 1));
        },
        cancel,
      });
      response(stream, headers);
      await expect(read()).rejects.toThrow('2 MiB');
      expect(cancel).toHaveBeenCalledOnce();
      expect(reads).toBeLessThanOrEqual(3);
      expect(vi.mocked(fetch).mock.calls[0]![1]!.signal?.aborted).toBe(true);
    }
  });
  it('returns direct image URLs and cancels the header probe without buffering image data', async () => {
    const cancel = vi.fn();
    response(new ReadableStream({ cancel }), { 'Content-Type': 'image/png', 'Content-Length': '100' });
    const first = await read();
    expect(first.text).toBeNull();
    expect(first.image).toMatch(/^\/api\/workspace\/file\?.*#preview-\d+$/);
    expect(first.image).not.toContain('base64');
    expect(cancel).toHaveBeenCalledOnce();
    response('', { 'Content-Type': 'image/png' });
    expect((await read()).image).not.toBe(first.image);
    response('', { 'Content-Type': 'image/png', 'Content-Length': String(limit + 1) });
    await expect(read()).rejects.toThrow('2 MiB');
  });
  it('keeps SVG in an image context and HTML in the existing sandboxed source-preview flow', async () => {
    response('<svg/>', { 'Content-Type': 'image/svg+xml' });
    expect((await read()).image).toBeTruthy();
    response('<script>untrusted()</script>', { 'Content-Type': 'text/html' });
    expect((await read()).text).toBe('<script>untrusted()</script>');
  });
  it('preserves HTTP errors and the external cancellation boundary', async () => {
    vi.stubGlobal('fetch', vi.fn().mockResolvedValue(new Response('{"error":"Denied"}', { status: 403 })));
    await expect(read()).rejects.toThrow('Denied');
    const signal = new AbortController();
    response('text');
    await readFile(target, signal.signal);
    const forwarded = vi.mocked(fetch).mock.calls[0]![1]!.signal!;
    signal.abort();
    expect(forwarded.aborted).toBe(true);
  });
});
