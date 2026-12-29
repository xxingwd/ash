import { ScrollArea } from './scroll-area';
import { createEffect, onCleanup, untrack } from 'solid-js';
import {
  DEFAULT_VIRTUAL_FILE_METRICS,
  DIFFS_TAG_NAME,
  VirtualizedFile,
  Virtualizer,
  type FileOptions,
} from '@pierre/diffs';
import { codeStyles, codeTheme, useCodeTheme } from '../code-view';
import { assignScroll } from '../reading';

export function FileViewer(props: { text: string; path: string; line?: number; position?: { top: number } }) {
  let scroll!: HTMLDivElement;
  let content!: HTMLDivElement;
  let reveal: (() => void) | undefined;
  const cancelReveal = () => {
    reveal = undefined;
  };
  const theme = useCodeTheme();
  const options = (): FileOptions<undefined, undefined> => ({
    theme: codeTheme(),
    themeType: theme(),
    disableFileHeader: true,
    overflow: 'wrap',
    disableLineNumbers: false,
    tokenizeMaxLineLength: 1000,
    unsafeCSS: codeStyles,
  });
  createEffect(() => {
    const file = { name: props.path, contents: props.text };
    const virtualizer = new Virtualizer();
    virtualizer.setup(scroll, content);
    const host = document.createElement(DIFFS_TAG_NAME);
    content.append(host);
    const viewer = new VirtualizedFile(untrack(options), virtualizer, {
      ...DEFAULT_VIRTUAL_FILE_METRICS,
      lineHeight: 22,
    });
    viewer.render({ file, fileContainer: host });
    createEffect(() => viewer.setOptions(options()));
    createEffect(() => {
      const line = props.line;
      if (!line) return;
      // Wrapped lines replace estimated heights as the virtualizer renders the target.
      reveal = () => {
        if (scroll.clientHeight > 0) {
          assignScroll(scroll, Math.max(0, (viewer.getLinePosition(line)?.top ?? 0) - 44));
        }
      };
      reveal();
      onCleanup(cancelReveal);
    });
    onCleanup(() => {
      viewer.cleanUp();
      virtualizer.cleanUp();
      content.replaceChildren();
    });
  });
  return (
    <ScrollArea
      position={props.position}
      onSizeChange={() => reveal?.()}
      onWheel={cancelReveal}
      onPointerDown={cancelReveal}
      onKeyDown={cancelReveal}
      class="source-view resource-scroll"
      ref={scroll}
      tabIndex={0}
      aria-label="文件内容"
    >
      <div class="code-content" ref={content} />
    </ScrollArea>
  );
}
