import { Index, Show, Suspense, createUniqueId, lazy } from 'solid-js';
import { createStore } from 'solid-js/store';
import type { FileChangeReading, MessageReading } from '../pane-state';
import type { FileChange, FileChangePatch, FileChanges } from '../protocol';
import { rpc } from '../rpc';

const Diff = lazy(() => import('./diff-viewer').then((module) => ({ default: module.DiffViewer })));
const PREVIEW_LIMIT = 5;

type FileState = FileChangeReading['files'][number];
type PatchState = FileState['patch'];

function lineLabel(file: FileChange) {
  const stats = file.stats;
  switch (stats.kind) {
    case 'lines':
      return `+${stats.added} -${stats.deleted}`;
    case 'binary':
      return '二进制';
    case 'oversized':
      return '过大';
    case 'unavailable':
      return '统计不可用';
  }
}

/** Pane reading state survives virtualized rows and view switches, including pending reads. */
export function FileChangeCard(props: {
  sessionId: string;
  messageId: string;
  changes: FileChanges;
  reading: MessageReading;
}) {
  const identity = createUniqueId();
  const panelId = (position: number) => `file-change-${identity}-${position}`;
  const [state, setState] = (props.reading.fileChanges ??= createStore<FileChangeReading>({
    showAll: false,
    files: {},
  }));
  const showAll = () => state.showAll;
  const files = () => props.changes.files;
  const single = () => props.changes.total === 1 && files().length === 1;
  const visible = () => (showAll() ? files() : files().slice(0, PREVIEW_LIMIT));
  const stateFor = (position: number): FileState =>
    state.files[position] ?? { open: false, patch: { kind: 'idle' } };
  const toggleFile = async (position: number) => {
    const { open, patch } = stateFor(position);
    setState('files', position, { open: !open, patch });
    if (open || patch.kind !== 'idle') return;

    // Capture the immutable target before IO; completion only updates this pane's retained store.
    const messageId = props.messageId;
    setState('files', position, 'patch', { kind: 'loading' });
    try {
      const result = await rpc.call<FileChangePatch>('session/fileChange', {
        session_id: props.sessionId,
        message_id: messageId,
        position,
      });
      setState('files', position, 'patch', { kind: 'loaded', text: result.patch });
    } catch {
      // A failed read can be retried on the next opening; an absent patch stays cached.
      setState('files', position, 'patch', { kind: 'idle' });
    }
  };
  return (
    <section class="file-changes" aria-label="文件变更" data-message-changes={props.messageId}>
      <Show when={!single()}>
        <div class="file-changes-summary">
          <span class="file-changes-title">{props.changes.total} 个文件</span>
          <span class="file-changes-counts">
            <span class="file-changes-added">+{props.changes.added}</span>
            <span class="file-changes-removed">-{props.changes.deleted}</span>
          </span>
        </div>
      </Show>
      <ul class="file-change-list">
        {/* The patch API identifies immutable rows by stored position. */}
        <Index each={visible()}>
          {(file, position) => (
            <li>
              <FileRow
                file={file()}
                open={stateFor(position).open}
                panelId={panelId(position)}
                onToggle={() => void toggleFile(position)}
              />
              <Show when={stateFor(position).open}>
                <PatchView id={panelId(position)} patch={stateFor(position).patch} />
              </Show>
            </li>
          )}
        </Index>
      </ul>
      <Show when={files().length > PREVIEW_LIMIT}>
        <button
          type="button"
          class="file-changes-more"
          aria-expanded={showAll()}
          onClick={() => setState('showAll', (open) => !open)}
        >
          {showAll() ? '收起' : `还有 ${files().length - PREVIEW_LIMIT} 个文件`}
        </button>
      </Show>
      <Show when={props.changes.total > files().length}>
        <p class="file-change-empty">
          已列出 {files().length} / {props.changes.total} 个文件
        </p>
      </Show>
    </section>
  );
}

function FileRow(props: { file: FileChange; open: boolean; panelId: string; onToggle: () => void }) {
  return (
    <button
      type="button"
      class="file-change-row"
      aria-expanded={props.open}
      aria-controls={props.panelId}
      onClick={props.onToggle}
    >
      <span
        class="file-change-path"
        title={
          props.file.previous_path ? `${props.file.previous_path} → ${props.file.path}` : props.file.path
        }
      >
        {props.file.path}
      </span>
      <span class="file-change-lines" classList={{ note: props.file.stats.kind !== 'lines' }}>
        {lineLabel(props.file)}
      </span>
    </button>
  );
}

function PatchView(props: { id: string; patch: PatchState }) {
  const text = () => (props.patch.kind === 'loaded' ? props.patch.text : null);
  return (
    <div id={props.id} class="file-change-diff" role="region" aria-label="文件差异">
      <Show
        when={props.patch.kind !== 'loading'}
        fallback={
          <p class="file-change-empty" role="status">
            正在加载差异…
          </p>
        }
      >
        <Show when={text()} fallback={<p class="file-change-empty">没有可显示的差异</p>}>
          {(patch) => (
            <Suspense
              fallback={
                <p class="file-change-empty" role="status">
                  正在加载差异视图…
                </p>
              }
            >
              <Diff text={patch()} style="unified" />
            </Suspense>
          )}
        </Show>
      </Show>
    </div>
  );
}
