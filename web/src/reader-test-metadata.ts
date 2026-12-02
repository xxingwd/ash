// Metadata responses for isolated reader tests; detailed reads remain individually controlled.
export function readerMetadata(method: string, params: Record<string, string>): unknown {
  switch (method) {
    case 'session/read':
      return { id: params.session_id, project_id: 'project' };
    case 'session/collaboration':
    case 'session/branches':
      return [];
    case 'project/read':
      return { id: params.project_id };
    default:
      return undefined;
  }
}
