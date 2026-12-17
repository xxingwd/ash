import { expect, it } from 'vite-plus/test';
import { commandSearch } from './command-search';

it('matches each term across labels, project names and keywords without rereading the list', () => {
  let reads = 0;
  const session = {
    get label() {
      reads++;
      return 'Build';
    },
    detail: '切换会话 · Project',
  };
  const action = { label: '打开项目', detail: '目录', keywords: 'Workspace' };
  const search = commandSearch([session, action]);
  expect(search(' project   BUILD ')).toEqual([session]);
  expect(search('打开 work')).toEqual([action]);
  expect(search('build work')).toEqual([]);
  expect(search('   ')).toEqual([session, action]);
  expect(reads).toBe(1);
});
