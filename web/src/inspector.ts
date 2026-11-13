import type { PanelSpec, Workspace } from './panels';
import { revealRight } from './layout';
import type { PreviewTarget } from './resource-target';
export type { Edit } from './edit-input';
export { editsOf } from './edit-input';
export type { PreviewTarget } from './resource-target';

/** Link and tool actions open bound instances without changing application context. */
export function inspect(workspace: Workspace | undefined, target: PreviewTarget) {
  switch (target.kind) {
    case 'file':
      return openPanel(workspace, {
        kind: 'explorer',
        directory: target.directory,
        path: target.path,
        line: target.line,
      });
    case 'url':
      return openPanel(workspace, { kind: 'web', url: target.url });
    case 'git':
    case 'edit':
    case 'commit':
      return openPanel(workspace, { kind: 'diff', target });
  }
}

export function openPanel(workspace: Workspace | undefined, spec: PanelSpec) {
  const id = workspace?.open(spec);
  if (id) revealRight();
  return id;
}
