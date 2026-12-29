import { afterEach, expect, it, vi } from 'vite-plus/test';
import { RpcClient } from './rpc-client';
import {
  activeTerminal,
  bindTerminalProject,
  newTerminal,
  terminalFocus,
  terminalOpen,
  toggleTerminal,
} from './terminal-state';

afterEach(() => bindTerminalProject(undefined));

it.each(['create', 'list', 'toggle'])(
  'does not open a previous worktree terminal after a delayed %s',
  async (stage) => {
    const rpc = new RpcClient();
    let session = 'A';
    const call = vi.spyOn(rpc, 'call').mockImplementation(async (method) => {
      if (method === 'terminal/create') {
        if (stage === 'create') session = 'B';
        return null;
      }
      expect(method).toBe('terminal/list');
      session = 'B';
      return [{ id: 'previous', project_id: 'project', title: 'A' }];
    });
    bindTerminalProject('project', rpc, () => session);
    await (stage === 'toggle' ? toggleTerminal() : newTerminal());
    expect(call).toHaveBeenCalled();
    expect(terminalOpen()).toBe(false);
    expect(terminalFocus()).toBe(0);
    expect(activeTerminal()).toBe('');
  },
);
