export type * from './protocol';
import type { Project as WireProject, Session } from './protocol';
export type Project = WireProject & { error?: string };
export type SessionView = Session;
