import { expect, test } from 'vite-plus/test';
import { fileIconKind } from './file-icon';

test.each([
  ['src/main.rs', 'code'],
  ['web/App.TSX', 'code'],
  ['src/style.css', 'code'],
  ['script.mjs', 'code'],
  ['config/app.toml', 'config'],
  ['package.json', 'config'],
  ['.env.local', 'config'],
  ['.gitignore', 'config'],
  ['Dockerfile.dev', 'config'],
  ['Cargo.lock', 'config'],
  ['README.md', 'text'],
  ['LICENSE', 'text'],
  ['notes.txt', 'text'],
  ['docs/guide.pdf', 'text'],
  ['assets/Logo.SVG', 'image'],
  ['C:\\assets\\image.png', 'image'],
  ['backup.tar.gz', 'archive'],
  ['vendor.7z', 'archive'],
  ['unknown.bin', 'file'],
  ['extensionless', 'file'],
  ['parent.rs/unknown', 'file'],
  ['parent.json/notes.md', 'text'],
  ['', 'file'],
] as const)('uses the %s filename to select a %s icon', (path, kind) => {
  expect(fileIconKind(path)).toBe(kind);
});
