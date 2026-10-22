import { createContext, useContext, type Accessor } from 'solid-js';
import type { Workspace } from './panels';

export const WorkspaceContext = createContext<Accessor<Workspace | undefined>>(() => undefined);
export const useWorkspace = () => useContext(WorkspaceContext);
