import { File, Folder, FolderOpen } from 'lucide-solid';
import { Dynamic } from 'solid-js/web';

export function FileIcon(props: { directory?: boolean; expanded?: boolean }) {
  return (
    <Dynamic
      component={props.directory ? (props.expanded ? FolderOpen : Folder) : File}
      class="file-type-icon"
      data-kind={props.directory ? 'folder' : 'file'}
      aria-hidden="true"
    />
  );
}
