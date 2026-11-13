import { FileIcon } from './file-icon';

export function ResourceTitle(props: { directory: string; path: string }) {
  const relative = () => {
    const prefix = `${props.directory.replace(/\/$/, '')}/`;
    return props.path.startsWith(prefix) ? props.path.slice(prefix.length) : props.path;
  };
  return (
    <>
      <FileIcon path={props.path} />
      <span class="resource-title" title={props.path}>
        <span class="resource-directory">
          {relative().split('/').slice(0, -1).join('/')}
          {relative().includes('/') ? '/' : ''}
        </span>
        <span class="resource-filename">{props.path.split('/').at(-1)}</span>
      </span>
    </>
  );
}
