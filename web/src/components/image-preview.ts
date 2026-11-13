import { onCleanup } from 'solid-js';
import type PhotoSwipe from 'photoswipe';
import { setNotice, setImagePreviewOpen } from '../overlays';
import { motionOptions } from '../motion';
import styles from './image-preview.module.css';

// PhotoSwipe owns the modal, gestures and focus trap. Keep one viewer across
// galleries; a late lazy import must not open a disposed or superseded gallery.
let active: PhotoSwipe | undefined;
let generation = 0;

// PhotoSwipe accepts trusted SVG strings. Lucide X, ChevronLeft and ZoomIn
// geometry (ISC) keeps the vendor controls consistent with the app icon set.
const icon = (content: string) =>
  `<svg class="pswp__icn" viewBox="0 0 24 24" aria-hidden="true" focusable="false">${content}</svg>`;
const closeIcon = icon('<path d="M18 6 6 18M6 6l12 12"/>');
const arrowIcon = icon('<path d="m15 18-6-6 6-6"/>');
const zoomIcon = icon('<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3M8 11h6M11 8v6"/>');

export function createImagePreview() {
  let viewer: PhotoSwipe | undefined;
  let disposed = false;
  let opening = false;
  onCleanup(() => {
    disposed = true;
    viewer?.destroy();
  });

  async function open(image: HTMLImageElement, root: HTMLElement) {
    if (opening || viewer) return;
    opening = true;
    const request = ++generation;
    const images =
      root instanceof HTMLImageElement
        ? [root]
        : [...root.querySelectorAll<HTMLImageElement>('img[data-image-preview]')];
    try {
      const [{ default: PhotoSwipe }] = await Promise.all([
        import('photoswipe'),
        import('photoswipe/style.css'),
      ]);
      if (disposed || request !== generation || !image.isConnected || !image.checkVisibility()) return;
      active?.destroy();
      const motion = motionOptions(root);
      const instance = new PhotoSwipe({
        dataSource: images.map((node) => ({
          src: node.currentSrc || node.src,
          width: node.naturalWidth,
          height: node.naturalHeight,
          alt: node.alt,
          element: node,
        })),
        index: images.indexOf(image),
        mainClass: styles.viewer,
        // Remain inside an existing Kobalte focus/dismissal boundary (drawers,
        // Markdown file previews) rather than becoming an outside interaction.
        appendToEl: root.closest<HTMLElement>('[role="dialog"]') ?? document.body,
        returnFocus: false,
        // PhotoSwipe ignores destroy/close while its opening transition runs.
        // Open synchronously so navigation and immediate Escape always dispose it.
        showHideAnimationType: 'none',
        zoomAnimationDuration: motion.duration,
        easing: motion.easing,
        bgClickAction: 'close',
        bgOpacity: 1,
        wheelToZoom: true,
        closeTitle: '关闭预览',
        closeSVG: closeIcon,
        zoomSVG: zoomIcon,
        arrowPrevSVG: arrowIcon,
        arrowNextSVG: arrowIcon,
        zoomTitle: '缩放图片',
        arrowPrevTitle: '上一张',
        arrowNextTitle: '下一张',
        errorMsg: '图片加载失败',
        indexIndicatorSep: ' / ',
      });
      viewer = active = instance;
      instance.on('afterInit', () => {
        instance.element?.setAttribute('aria-label', '图片预览');
        instance.element?.setAttribute('aria-modal', 'true');
        // Escape belongs to the viewer, not an enclosing drawer/dialog.
        instance.element?.addEventListener('keydown', (event) => {
          if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            instance.close();
          }
        });
      });
      instance.on('contentLoadImage', ({ content }) => {
        if (content.element instanceof HTMLImageElement) content.element.referrerPolicy = 'no-referrer';
      });
      // Lazy thumbnails may not have dimensions when the gallery opens. Use
      // the decoded image's real dimensions, never an invented aspect ratio.
      instance.on('loadComplete', ({ content, slide, isError }) => {
        if (isError || !(content.element instanceof HTMLImageElement) || content.width) return;
        content.width = slide.width = content.data.width = content.element.naturalWidth;
        content.height = slide.height = content.data.height = content.element.naturalHeight;
        slide.resize();
      });
      instance.on('destroy', () => {
        viewer = undefined;
        if (active === instance) {
          active = undefined;
          setImagePreviewOpen(false);
        }
        if (!disposed && image.isConnected) image.focus({ preventScroll: true });
      });
      setImagePreviewOpen(true);
      instance.init();
    } catch (error) {
      if (!disposed && request === generation) setNotice(`无法打开图片预览：${String(error)}`);
    } finally {
      opening = false;
    }
  }

  function target(event: MouseEvent | KeyboardEvent) {
    return event.target instanceof HTMLImageElement && event.target.hasAttribute('data-image-preview')
      ? event.target
      : undefined;
  }
  return {
    class: styles.gallery,
    onClick: (event: MouseEvent & { currentTarget: HTMLElement }) => {
      const image = target(event);
      if (!image || event.button !== 0 || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey)
        return false;
      event.preventDefault();
      event.stopPropagation();
      void open(
        image,
        event.currentTarget.closest<HTMLElement>('[data-image-gallery]') ?? event.currentTarget,
      );
      return true;
    },
    onKeyDown: (event: KeyboardEvent & { currentTarget: HTMLElement }) => {
      const image = target(event);
      if (!image || event.repeat || (event.key !== 'Enter' && event.key !== ' ')) return;
      event.preventDefault();
      event.stopPropagation();
      void open(
        image,
        event.currentTarget.closest<HTMLElement>('[data-image-gallery]') ?? event.currentTarget,
      );
    },
  };
}
