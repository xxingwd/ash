type ProjectWrite =
  | { kind: 'register'; directory: string; name: string | null }
  | { kind: 'rename'; project_id: string; name: string | null }
  | { kind: 'archive'; project_id: string }
  | { kind: 'reorder'; project_id: string; before_project_id: string | null };

type ProjectRpc = { call: (method: string, params: object) => Promise<unknown> };

export type { ProjectWrite };

/** Writes return receipts only; the catalog watch owns project rows and order. */
export function writeProject(rpc: ProjectRpc, write: ProjectWrite) {
  switch (write.kind) {
    case 'register':
      return rpc.call('project/create', { directory: write.directory, name: write.name });
    case 'rename':
      return rpc.call('project/rename', { project_id: write.project_id, name: write.name });
    case 'archive':
      return rpc.call('project/remove', { project_id: write.project_id });
    case 'reorder':
      return rpc.call('project/reorder', {
        project_id: write.project_id,
        before_project_id: write.before_project_id,
      });
  }
}
