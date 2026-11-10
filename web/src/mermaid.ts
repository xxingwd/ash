import DOMPurify from 'dompurify';
import type { MermaidRenderer } from './mermaid-frame';

let renderer: Promise<MermaidRenderer> | undefined;
let pending = Promise.resolve();

function loadRenderer(): Promise<MermaidRenderer> {
  return (renderer ??= new Promise((resolve, reject) => {
    const frame = document.createElement('iframe');
    frame.src = '/mermaid-frame.html';
    frame.title = 'Mermaid renderer';
    frame.setAttribute('aria-hidden', 'true');
    frame.setAttribute('sandbox', 'allow-scripts allow-same-origin');
    frame.inert = true;
    frame.style.cssText =
      'position:fixed;inset:0;width:100%;height:100%;visibility:hidden;pointer-events:none;border:0';
    frame.onload = () => {
      const render = frame.contentWindow?.ashRenderMermaid;
      if (render) resolve(render);
      else reject(new Error('Mermaid renderer unavailable'));
    };
    frame.onerror = () => reject(new Error('Mermaid renderer unavailable'));
    document.body.append(frame);
  }));
}

// Mermaid has global configuration. Serialize calls in its isolated document so
// concurrent diagrams cannot borrow another diagram's theme or configuration.
export function renderMermaid(source: string, dark: boolean): Promise<string> {
  const result = pending.then(async () => {
    const render = await loadRenderer();
    const svg = DOMPurify.sanitize(await render(source, dark), {
      USE_PROFILES: { svg: true, svgFilters: true },
      FORBID_TAGS: ['foreignObject', 'image', 'a'],
    });
    const template = document.createElement('template');
    template.innerHTML = svg;
    const image = template.content.querySelector('svg');
    if (!image) throw new Error('Mermaid returned no SVG');
    // Explicit intrinsic dimensions keep SVG images responsive without the
    // browser's 300x150 fallback for Mermaid's percentage width.
    const { width, height } = image.viewBox.baseVal;
    image.setAttribute('width', String(width));
    image.setAttribute('height', String(height));
    // SVG image context disables scripts and external resources, including CSS
    // URLs that an HTML sanitizer cannot safely interpret. Never inline this SVG.
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new XMLSerializer().serializeToString(image))}`;
  });
  pending = result.then(
    () => undefined,
    () => undefined,
  );
  return result;
}
