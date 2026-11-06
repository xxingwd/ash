import { batch, createSignal, type Signal } from 'solid-js';
import type { PreviewTarget } from './inspector';
import type { BrowserState } from './panel-state';
import type { ResourceView } from './detail-state';
import type { DebugState } from './debug-state';

export type PanelSpec =
  | { kind: 'debug'; sessionId: string | null }
  | { kind: 'agent'; sessionId: string | null; name: string }
  | { kind: 'explorer'; directory: string; path?: string; line?: number }
  | { kind: 'git'; directory: string; path?: string }
  | { kind: 'web'; url: string }
  | { kind: 'diff'; target: Extract<PreviewTarget, { kind: 'git' | 'edit' | 'commit' }> };
export type PanelInstance = {
  id: string;
  fixed: boolean;
  spec: PanelSpec;
  opened: Signal<boolean>;
  browser?: BrowserState;
  view?: ResourceView;
  debug?: DebugState;
};
export type Workspace = ReturnType<typeof createWorkspace>;

/** Passive, session-owned state. Components own requests and subscriptions while mounted. */
export function createWorkspace(sessionId: () => string | null, directory: string) {
  const fixed: PanelInstance[] = [
    {
      id: 'info',
      fixed: true,
      opened: createSignal(false),
      spec: {
        kind: 'agent',
        get sessionId() {
          return sessionId();
        },
        name: '信息',
      },
    },
    { id: 'files', fixed: true, opened: createSignal(false), spec: { kind: 'explorer', directory } },
    { id: 'git', fixed: true, opened: createSignal(false), spec: { kind: 'git', directory } },
    {
      id: 'debug',
      fixed: true,
      opened: createSignal(false),
      spec: {
        kind: 'debug',
        get sessionId() {
          return sessionId();
        },
      },
    },
  ];
  const [panels, setPanels] = createSignal(fixed);
  const [active, setActive] = createSignal('info');
  let inspection: AbortController | undefined;
  const cancelInspection = () => {
    inspection?.abort();
    inspection = undefined;
  };
  const beginInspection = () => {
    cancelInspection();
    inspection = new AbortController();
    return inspection.signal;
  };
  const select = (id: string) => {
    cancelInspection();
    setActive(id);
  };
  const find = (id: string) => panels().find((panel) => panel.id === id);
  function open(spec: PanelSpec) {
    if (spec.kind === 'web') {
      try {
        if (!['http:', 'https:'].includes(new URL(spec.url).protocol)) return;
      } catch {
        return;
      }
    }
    cancelInspection();
    const id = `panel:${encodeURIComponent(JSON.stringify(identity(spec)))}`;
    setPanels((previous) => {
      const existing = previous.find((panel) => panel.id === id);
      const panel = existing ?? { id, fixed: false, opened: createSignal(false), spec };
      // Preserve instance state when a link requests another line of the same file.
      panel.spec = spec;
      return [...fixed, ...[...previous.filter((item) => !item.fixed && item.id !== id), panel].slice(-8)];
    });
    // Kobalte registers the new tab before selecting it.
    queueMicrotask(() => {
      if (find(id)) setActive(id);
    });
    return id;
  }
  function close(id: string) {
    const panel = find(id);
    if (!panel || panel.fixed) return;
    const index = panels().indexOf(panel);
    batch(() => {
      setPanels((previous) => previous.filter((item) => item !== panel));
      if (active() === id) select(panels()[Math.max(0, index - 1)]?.id ?? 'info');
    });
  }
  return { panels, active, select, find, open, close, beginInspection };
}

function identity(spec: PanelSpec) {
  switch (spec.kind) {
    case 'agent':
      return ['agent', spec.sessionId];
    case 'debug':
      return ['debug', spec.sessionId];
    case 'explorer':
    case 'git': {
      const path = !spec.path
        ? ''
        : spec.path.startsWith('/')
          ? spec.path
          : `${spec.directory.replace(/\/$/, '')}/${spec.path}`;
      return [spec.kind, spec.directory, path];
    }
    case 'web':
      return ['web', spec.url];
    case 'diff':
      return ['diff', spec.target];
  }
}
export function panelDescription(panel: PanelInstance): string {
  const spec = panel.spec;
  switch (spec.kind) {
    case 'agent':
      return spec.sessionId ? `${spec.name} · ${spec.sessionId}` : spec.name;
    case 'debug':
      return spec.sessionId ? `调试 · ${spec.sessionId}` : '调试';
    case 'explorer':
    case 'git':
      return spec.path || spec.directory;
    case 'web':
      return spec.url;
    case 'diff':
      return spec.target.kind === 'commit'
        ? `${spec.target.hash.slice(0, 7)} ${spec.target.subject}`
        : spec.target.path;
  }
}
export function panelTitle(panel: PanelInstance): string {
  if (panel.spec.kind === 'debug') return '调试';
  if (panel.fixed) return panel.id === 'info' ? '信息' : panel.id === 'files' ? '文件' : 'Git';
  const spec = panel.spec;
  if (spec.kind === 'agent') return spec.name;
  if (spec.kind === 'web') return new URL(spec.url).hostname;
  if (spec.kind === 'diff' && spec.target.kind === 'commit') return spec.target.hash.slice(0, 7);
  return panelDescription(panel).split('/').filter(Boolean).at(-1) || '/';
}
