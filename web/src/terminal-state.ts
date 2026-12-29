import { batch, createSignal } from 'solid-js';
import { v4 as newId } from 'uuid';
import { focusPrimaryInput, setNotice } from './overlays';
import type { RpcClient } from './rpc-client';
import { readPreference, writePreference } from './preferences';

import type { Terminal } from './protocol';
export type TerminalTab = Terminal;
export const [terminalTabs, setTerminalTabs] = createSignal<TerminalTab[]>([]);
export const [activeTerminal, setActiveTerminal] = createSignal('');
export const [terminalOpen, setTerminalOpen] = createSignal(false);
export const [terminalFocus, setTerminalFocus] = createSignal(0);
export const [terminalProject, setTerminalProject] = createSignal<string | undefined>();
const pendingCreation = new Map<string, string>();
let worktreeSession: () => string | undefined;
let client: RpcClient | undefined;
let generation = 0;
let request = 0;
export const [terminalCreating, setTerminalCreating] = createSignal(false);
const report = (error: unknown) => setNotice(error instanceof Error ? error.message : String(error));
function savedHeight() {
  try {
    return Number(localStorage.getItem('ash:terminal-height')) || 280;
  } catch {
    return 280;
  }
}
export const [terminalHeight, setTerminalHeight] = createSignal(savedHeight());
export function resizeTerminal(value: number, available: number) {
  setTerminalHeight(Math.max(120, Math.min(value, Math.max(120, available - 240))));
}
export function saveTerminalHeight() {
  try {
    localStorage.setItem('ash:terminal-height', String(terminalHeight()));
  } catch {
    /* Storage may be disabled. */
  }
}
function saveSelection() {
  const project = terminalProject();
  if (project) {
    writePreference(`ash:terminal:${project}:selected`, activeTerminal());
    writePreference(`ash:terminal:${project}:open`, String(terminalOpen()));
  }
}
export function bindTerminalProject(
  project: string | undefined,
  rpc?: RpcClient,
  session: () => string | undefined = () => undefined,
) {
  worktreeSession = session;
  if (project === terminalProject() && client === rpc) return;
  client = rpc;
  generation++;
  request++;
  const selected = project ? readPreference(`ash:terminal:${project}:selected`) : null;
  const open = project ? readPreference(`ash:terminal:${project}:open`) === 'true' : false;
  batch(() => {
    setTerminalProject(project);
    setTerminalTabs([]);
    setActiveTerminal(selected ?? '');
    setTerminalOpen(open);
    setTerminalFocus(0);
  });
}
async function refreshTerminals() {
  const project = terminalProject();
  const rpc = client;
  if (!project || !rpc) return;
  const owner = generation;
  const session = worktreeSession();
  const version = ++request;
  const terminals = await rpc.call<TerminalTab[]>('terminal/list', { project_id: project });
  if (owner !== generation || version !== request || session !== worktreeSession()) return false;
  const previous = new Map(terminalTabs().map((tab) => [tab.id, tab]));
  batch(() => {
    setTerminalTabs(
      terminals.map((tab) => {
        const old = previous.get(tab.id);
        return old?.title === tab.title ? old : tab;
      }),
    );
    if (!terminals.some((tab) => tab.id === activeTerminal())) setActiveTerminal(terminals[0]?.id ?? '');
    if (!terminals.length) setTerminalOpen(false);
  });
  for (const [key, id] of pendingCreation)
    if (terminals.some((tab) => tab.id === id)) pendingCreation.delete(key);
  saveSelection();
  return true;
}
export async function newTerminal() {
  const project = terminalProject();
  const rpc = client;
  if (!project || !rpc || terminalCreating()) return;
  setTerminalCreating(true);
  const owner = generation;
  const session = worktreeSession();
  const key = session ?? project;
  const id = pendingCreation.get(key) ?? newId();
  pendingCreation.set(key, id);
  try {
    await rpc.call<TerminalTab>('terminal/create', {
      project_id: project,
      terminal_id: id,
      session_id: session,
    });
    pendingCreation.delete(key);
    if (owner !== generation || session !== worktreeSession()) return;
    if (!(await refreshTerminals())) return;
    setActiveTerminal(id);
    setTerminalOpen(true);
    saveSelection();
    focusTerminal();
  } catch (error) {
    report(error);
  } finally {
    setTerminalCreating(false);
  }
}
export function focusTerminal() {
  setTerminalFocus((value) => value + 1);
}
export function selectTerminal(id: string) {
  setActiveTerminal(id);
  saveSelection();
  focusTerminal();
}
export function hideTerminal() {
  setTerminalOpen(false);
  saveSelection();
  focusPrimaryInput({ preventScroll: true });
}
export async function toggleTerminal() {
  if (terminalOpen()) hideTerminal();
  else {
    try {
      if (!(await refreshTerminals())) return;
      if (!terminalTabs().length) await newTerminal();
      else {
        setTerminalOpen(true);
        saveSelection();
        focusTerminal();
      }
    } catch (error) {
      report(error);
    }
  }
}
export async function closeTerminal(id: string) {
  const project = terminalProject();
  const rpc = client;
  if (!project || !rpc) return;
  const owner = generation;
  const restoreFocus = !!document.activeElement?.closest('.terminal-dock');
  try {
    await rpc.call('terminal/stop', { project_id: project, terminal_id: id });
    if (owner !== generation) return;
    if (!(await refreshTerminals()) || !restoreFocus) return;
    if (terminalTabs().length) focusTerminal();
    else focusPrimaryInput({ preventScroll: true });
  } catch (error) {
    report(error);
  }
}
export function terminalExited() {
  const restoreFocus = !!document.activeElement?.closest('.terminal-dock');
  void refreshTerminals()
    .then((refreshed) => {
      if (!refreshed || !restoreFocus) return;
      if (terminalTabs().length) focusTerminal();
      else focusPrimaryInput({ preventScroll: true });
    })
    .catch(report);
}
export function restoreTerminals() {
  if (terminalOpen() || terminalTabs().length) void refreshTerminals().catch(report);
}
