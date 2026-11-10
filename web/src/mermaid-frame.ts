export type MermaidRenderer = (source: string, dark: boolean) => Promise<string>;

declare global {
  interface Window {
    ashRenderMermaid?: MermaidRenderer;
  }
}

let sequence = 0;
// This module only runs inside mermaid-frame.html. Its CSP blocks resource loads
// during Mermaid's DOM measurement, before the parent can sanitize the SVG.
window.ashRenderMermaid = async (source, dark) => {
  const { default: mermaid } = await import('mermaid');
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: 'strict',
    suppressErrorRendering: true,
    theme: dark ? 'dark' : 'neutral',
    fontFamily: 'Inter, sans-serif',
    htmlLabels: false,
    flowchart: { htmlLabels: false },
    secure: Object.keys(mermaid.mermaidAPI.getConfig()),
  });
  const scratch = document.createElement('div');
  document.body.append(scratch);
  try {
    return (await mermaid.render(`ash-mermaid-${++sequence}`, source, scratch)).svg;
  } finally {
    scratch.remove();
  }
};
