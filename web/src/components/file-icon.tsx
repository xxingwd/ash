import { File, FileCode, FileCog, FileText, FileImage, FileArchive, Folder, FolderOpen } from 'lucide-solid';
import { Dynamic } from 'solid-js/web';
import { fileIconKind } from '../file-icon';

const fileIcons = {
  file: File,
  code: FileCode,
  config: FileCog,
  text: FileText,
  image: FileImage,
  archive: FileArchive,
};

export function FileIcon(props: { path?: string; directory?: boolean; expanded?: boolean }) {
  return (
    <Dynamic
      component={
        props.directory ? (props.expanded ? FolderOpen : Folder) : fileIcons[fileIconKind(props.path)]
      }
      class="file-type-icon"
      data-kind={props.directory ? 'folder' : 'file'}
      data-file-type={props.directory ? undefined : fileIconKind(props.path)}
      aria-hidden="true"
    />
  );
}
