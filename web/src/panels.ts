import { batch, createSignal } from 'solid-js';
import { revealRight } from './layout';
import type { PreviewTarget } from './inspector';

export type ProjectBinding = { mode: 'current' } | { mode: 'bound'; directory: string; path: string };
export type PanelSpec =
  | {
      kind: 'agent';
      source: { mode: 'current' } | { mode: 'bound'; sessionId: string; agentId: string; name: string };
    }
  | { kind: 'explorer'; source: ProjectBinding; line?: number }
  | { kind: 'git'; source: ProjectBinding }
  | { kind: 'web'; url: string }
  | { kind: 'diff'; target: Extract<PreviewTarget, { kind: 'git' | 'edit' }> };
export type PanelInstance = { id: string; fixed: boolean; spec: PanelSpec };
export const fixedPanels: readonly PanelInstance[] = [
  { id: 'info', fixed: true, spec: { kind: 'agent', source: { mode: 'current' } } },
  { id: 'files', fixed: true, spec: { kind: 'explorer', source: { mode: 'current' } } },
  { id: 'git', fixed: true, spec: { kind: 'git', source: { mode: 'current' } } },
];
const [instances, setInstances] = createSignal<PanelInstance[]>([]);
export const panelList = () => [...fixedPanels, ...instances()];
export const [activePanel, setActivePanel] = createSignal('info');
export const findPanel = (id: string) => panelList().find((panel) => panel.id === id);

function identity(spec: PanelSpec) {
  switch (spec.kind) {
    case 'agent':
      return spec.source.mode === 'bound' ? ['agent', spec.source.sessionId, spec.source.agentId] : ['agent'];
    case 'explorer':
    case 'git': {
      const source = spec.source;
      const path =
        source.mode === 'bound'
          ? source.path.startsWith('/')
            ? source.path
            : `${source.directory.replace(/\/$/, '')}/${source.path}`
          : '';
      return [spec.kind, source.mode, source.mode === 'bound' ? source.directory : '', path];
    }
    case 'web':
      return ['web', spec.url];
    case 'diff':
      return ['diff', spec.target];
  }
}
export function openPanel(spec: PanelSpec) {
  if (spec.kind === 'web') {
    try {
      if (!['http:', 'https:'].includes(new URL(spec.url).protocol)) return;
    } catch {
      return;
    }
  }
  const id = `panel:${encodeURIComponent(JSON.stringify(identity(spec)))}`;
  setInstances((previous) => {
    const existing = previous.find((panel) => panel.id === id);
    const same =
      existing &&
      (spec.kind !== 'explorer' || existing.spec.kind !== 'explorer' || spec.line === existing.spec.line);
    const panel = same ? existing : { id, fixed: false, spec };
    return [...previous.filter((item) => item.id !== id), panel].slice(-8);
  });
  // Kobalte must register a new tab before it can be selected.
  queueMicrotask(() => {
    if (findPanel(id)) setActivePanel(id);
  });
  revealRight();
  return id;
}
export function closePanel(id: string) {
  const panel = findPanel(id);
  if (!panel || panel.fixed) return;
  const index = panelList().findIndex((item) => item.id === id);
  batch(() => {
    setInstances((previous) => previous.filter((item) => item.id !== id));
    if (activePanel() === id) setActivePanel(panelList()[Math.max(0, index - 1)]?.id ?? 'info');
  });
}
export function resetPanels() {
  batch(() => {
    setInstances([]);
    setActivePanel('info');
  });
}

export function panelDescription(panel: PanelInstance): string {
  const spec = panel.spec;
  switch (spec.kind) {
    case 'agent':
      return spec.source.mode === 'current'
        ? '当前 Agent 信息'
        : `${spec.source.name} · ${spec.source.agentId}`;
    case 'explorer':
    case 'git':
      return spec.source.mode === 'current'
        ? spec.kind === 'git'
          ? '当前项目 Git'
          : '当前项目文件'
        : spec.source.path || spec.source.directory;
    case 'web':
      return spec.url;
    case 'diff':
      return spec.target.path;
  }
}
export function panelTitle(panel: PanelInstance): string {
  if (panel.fixed) return panel.id === 'info' ? '信息' : panel.id === 'files' ? '文件' : 'Git';
  const spec = panel.spec;
  if (spec.kind === 'agent') return spec.source.mode === 'bound' ? spec.source.name : 'Agent';
  if (spec.kind === 'web') return new URL(spec.url).hostname;
  return panelDescription(panel).split('/').filter(Boolean).at(-1) || '/';
}
