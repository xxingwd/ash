import { motionOptions } from './motion';

type Layout = { height: number; selected: boolean };

/** Stable timeline nodes stay in place. Only explicit disclosure height may animate. */
export function createTranscriptMotion(host: HTMLElement) {
  const animations = new Set<Animation>();
  const hasSelection = () => {
    const selection = window.getSelection();
    return !!(
      selection?.rangeCount &&
      !selection.isCollapsed &&
      selection.getRangeAt(0).intersectsNode(host)
    );
  };
  const cancel = () => {
    for (const animation of animations) animation.cancel();
    animations.clear();
    host.removeAttribute('data-motion');
  };
  const conversation = host.closest('.conversation');
  const gestures = ['wheel', 'touchstart', 'pointerdown', 'keydown'] as const;
  for (const event of gestures)
    conversation?.addEventListener(event, cancel, { capture: true, passive: true });
  const select = () => {
    if (hasSelection()) cancel();
  };
  document.addEventListener('selectionchange', select);
  const run = (node: HTMLElement, keyframes: Keyframe[], options: KeyframeAnimationOptions) => {
    const animation = node.animate(keyframes, options);
    animations.add(animation);
    const release = () => {
      animations.delete(animation);
      if (!animations.size) host.removeAttribute('data-motion');
    };
    void animation.finished.then(release, release);
    return animation;
  };
  return {
    cancel,
    capture(): Layout {
      // Capture the current visual height before canceling a rapid reversal.
      const height = host.getBoundingClientRect().height;
      cancel();
      return {
        height,
        selected: hasSelection(),
      };
    },
    play(before: Layout) {
      const options = motionOptions(host);
      if (!(options.duration > 0) || !host.isConnected || before.selected || hasSelection()) return;
      const height = host.getBoundingClientRect().height;
      let resize: Animation | undefined;
      if (Math.abs(height - before.height) > 1) {
        host.dataset.motion = '';
        // Measured runtime geometry, not an alternative component skin. Layout observers see
        // the changing height; their existing reading-anchor/follow policy remains authoritative.
        resize = run(host, [{ height: `${before.height}px` }, { height: `${height}px` }], options);
        const animation = resize;
        const deadline = performance.now() + options.duration;
        let target = height;
        // Process pages and lazy tool results may arrive during the fold. Observe natural
        // child geometry, never the animated host itself, and keep the original deadline.
        const sizes = new ResizeObserver(() => {
          if (animation.playState !== 'running') return;
          const children = [...host.children].filter(
            (node): node is HTMLElement => node instanceof HTMLElement && !node.hidden,
          );
          const first = children[0];
          const last = children.at(-1);
          const natural =
            first && last ? last.getBoundingClientRect().bottom - first.getBoundingClientRect().top : 0;
          if (Math.abs(natural - target) <= 1) return;
          const from = host.getBoundingClientRect().height;
          target = natural;
          if (animation.effect instanceof KeyframeEffect) {
            animation.effect.setKeyframes([{ height: `${from}px` }, { height: `${natural}px` }]);
            animation.effect.updateTiming({ duration: Math.max(0, deadline - performance.now()) });
            animation.currentTime = 0;
          }
        });
        for (const child of host.children) sizes.observe(child);
        void animation.finished.then(
          () => sizes.disconnect(),
          () => sizes.disconnect(),
        );
      }
      return resize;
    },
    dispose() {
      cancel();
      for (const event of gestures) conversation?.removeEventListener(event, cancel, true);
      document.removeEventListener('selectionchange', select);
    },
  };
}
