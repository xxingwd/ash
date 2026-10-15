import { ScrollArea } from './scroll-area';
import { For, Show, createEffect, createMemo, onCleanup, untrack } from 'solid-js';
import {
  DIFFS_TAG_NAME,
  VirtualizedFileDiff,
  Virtualizer,
  parsePatchFiles,
  type FileDiffOptions,
} from '@pierre/diffs';
import { codeStyles, codeTheme, useCodeTheme } from '../code-view';

export function DiffViewer(props: { text: string; style: 'unified' | 'split' }) {
  let scroll!: HTMLDivElement;
  let content!: HTMLDivElement;
  const theme = useCodeTheme();
  const parsed = createMemo(() => {
    try {
      return {
        files: parsePatchFiles(props.text, undefined, true).flatMap((patch) => patch.files),
        error: false,
      };
    } catch {
      return { files: [], error: true };
    }
  });
  const changes = createMemo(() =>
    parsed()
      .files.flatMap((file) => file.hunks)
      .reduce(
        (sum, hunk) => ({
          additions: sum.additions + hunk.additionLines,
          deletions: sum.deletions + hunk.deletionLines,
        }),
        { additions: 0, deletions: 0 },
      ),
  );
  const options = (): FileDiffOptions<undefined, undefined> => ({
    theme: codeTheme(),
    themeType: theme(),
    diffStyle: props.style,
    disableFileHeader: true,
    diffIndicators: 'bars',
    overflow: 'wrap',
    disableLineNumbers: false,
    lineDiffType: 'word-line',
    maxLineDiffLength: 1000,
    tokenizeMaxLineLength: 1000,
    hunkSeparators: 'line-info-basic',
    // Match OpenCode's subdued separators and solid change indicators.
    unsafeCSS:
      codeStyles +
      `
      :host {
        --diffs-bg-separator-override: light-dark(
          color-mix(in lab, var(--diffs-bg) 98%, var(--diffs-mixer)),
          color-mix(in lab, var(--diffs-bg) 95%, var(--diffs-mixer))
        );
      }
      [data-indicators='bars'] [data-column-number][data-line-type='change-addition']::before,
      [data-indicators='bars'] [data-column-number][data-line-type='change-deletion']::before { width: 2px; }
      [data-indicators='bars'] [data-column-number][data-line-type='change-deletion']::before {
        background-image: none;
        background-color: var(--diffs-deletion-base);
      }
      [data-content-buffer] { background-image: none; background-color: var(--diffs-bg-context-gutter); }
    `,
  });
  createEffect(() => {
    const files = parsed().files.filter((file) => file.hunks.length);
    if (!content || !files.length) return;
    const virtualizer = new Virtualizer();
    virtualizer.setup(scroll, content);
    const viewers = files.map((file) => {
      const host = document.createElement(DIFFS_TAG_NAME);
      content.append(host);
      const viewer = new VirtualizedFileDiff(untrack(options), virtualizer, { lineHeight: 22 });
      viewer.render({ fileDiff: file, fileContainer: host });
      return viewer;
    });
    createEffect(() => {
      const settings = options();
      viewers.forEach((viewer) => viewer.setOptions(settings));
    });
    onCleanup(() => {
      viewers.forEach((viewer) => viewer.cleanUp());
      virtualizer.cleanUp();
      content.replaceChildren();
    });
  });
  return (
    <ScrollArea
      class="resource-scroll diff-view"
      ref={scroll}
      tabIndex={0}
      aria-label={props.style === 'split' ? '并排差异' : '统一差异'}
      data-diff-style={props.style}
    >
      <Show when={changes().additions || changes().deletions}>
        <div
          class="diff-summary"
          aria-label={`新增 ${changes().additions} 行，删除 ${changes().deletions} 行`}
        >
          <span>+{changes().additions}</span>
          <span>−{changes().deletions}</span>
        </div>
      </Show>
      <div class="diff-content" ref={content} />
      <Show when={!parsed().files.some((file) => file.hunks.length)}>
        <Show
          when={parsed().error}
          fallback={
            <p class="resource-empty">
              {props.text.includes('Binary')
                ? '二进制文件已更改，无法显示文本差异。'
                : props.text
                  ? '文件名称或属性发生变更，没有文本差异。'
                  : '没有文本差异。'}
            </p>
          }
        >
          <pre class="diff-fallback">
            <For each={props.text.split('\n')}>
              {(line, index) => (
                <span class="diff-fallback-line">
                  <span class="diff-fallback-number" aria-hidden="true">
                    {index() + 1}
                  </span>
                  <span>{line || '\u00a0'}</span>
                </span>
              )}
            </For>
          </pre>
        </Show>
      </Show>
    </ScrollArea>
  );
}
