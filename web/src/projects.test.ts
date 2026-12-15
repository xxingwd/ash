import { expect, it, vi } from 'vite-plus/test';
import { writeProject } from './projects';

it('uses exact candidate methods, keeps directory paths literal and sends explicit nullable fields', async () => {
  const receipt = { id: 'P', directory: '/fixture/project ', name: null, archived: false };
  const call = vi.fn().mockResolvedValueOnce(receipt).mockResolvedValue(null);
  const rpc = { call };
  await expect(
    writeProject(rpc, { kind: 'register', directory: receipt.directory, name: null }),
  ).resolves.toBe(receipt);
  await writeProject(rpc, { kind: 'rename', project_id: 'P', name: null });
  await writeProject(rpc, { kind: 'archive', project_id: 'P' });
  await writeProject(rpc, { kind: 'reorder', project_id: 'P', before_project_id: 'Q' });
  await writeProject(rpc, { kind: 'reorder', project_id: 'P', before_project_id: null });
  expect(call.mock.calls).toEqual([
    ['project/create', { directory: receipt.directory, name: null }],
    ['project/rename', { project_id: 'P', name: null }],
    ['project/remove', { project_id: 'P' }],
    ['project/reorder', { project_id: 'P', before_project_id: 'Q' }],
    ['project/reorder', { project_id: 'P', before_project_id: null }],
  ]);
});

it('reports an archive rejection without automatic mutation retry or extra read', async () => {
  const error = new Error('项目存在运行中的会话');
  const call = vi.fn().mockRejectedValue(error);
  await expect(writeProject({ call }, { kind: 'archive', project_id: 'P' })).rejects.toBe(error);
  expect(call.mock.calls).toEqual([['project/remove', { project_id: 'P' }]]);
});
