// File type artwork from OpenCode v2.0.28; see web/THIRD_PARTY_NOTICES.md.
import sprite from '../assets/file-icons.svg';

const extensions: Record<string, string> = {
  rs: 'Rust',
  ts: 'Typescript',
  tsx: 'React_ts',
  js: 'Javascript',
  jsx: 'React',
  mjs: 'Javascript',
  cjs: 'Javascript',
  json: 'Json',
  yaml: 'Yaml',
  yml: 'Yaml',
  toml: 'Toml',
  md: 'Markdown',
  py: 'Python',
  go: 'Go',
  html: 'Html',
  css: 'Css',
  sh: 'Console',
  bash: 'Console',
  sql: 'Database',
  svg: 'Svg',
  png: 'Image',
  jpg: 'Image',
};
const names: Record<string, string> = {
  'cargo.toml': 'Rust',
  'cargo.lock': 'Rust',
  'package.json': 'Nodejs',
  'package-lock.json': 'Nodejs',
  'bun.lock': 'Bun',
  dockerfile: 'Docker',
  '.gitignore': 'Git',
  license: 'Certificate',
  'readme.md': 'Readme',
};
export function FileIcon(props: { name: string; directory?: boolean; expanded?: boolean }) {
  const icon = () =>
    props.directory
      ? props.expanded
        ? 'FolderOpen'
        : 'Folder'
      : (names[props.name.toLowerCase()] ??
        extensions[props.name.split('.').at(-1)?.toLowerCase() ?? ''] ??
        'Document');
  return (
    <svg class="file-type-icon" aria-hidden="true" viewBox="0 0 24 24">
      <use href={`${sprite}#${icon()}`} />
    </svg>
  );
}
