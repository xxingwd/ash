import { motionOptions } from './motion';

/** Execute a scroll motion; the controller owns placement and whether it may continue. */
export function createScrollMotion() {
  let frame = 0;
  const cancel = () => {
    cancelAnimationFrame(frame);
    frame = 0;
  };
  return {
    active: () => frame !== 0,
    cancel,
    start(options: {
      host: HTMLElement;
      target: () => number;
      place: (top: number) => void;
      canContinue: () => boolean;
    }) {
      const { host, target, place, canContinue } = options;
      const { duration, easing } = motionOptions(host);
      if (duration <= 0 || Math.abs(target() - host.scrollTop) <= 1) {
        place(target());
        return;
      }
      const from = host.scrollTop;
      const started = performance.now();
      // Let the browser evaluate the shared CSS easing without animating a DOM node.
      const timing = new KeyframeEffect(null, [], { duration, easing, fill: 'both' });
      const clock = new Animation(timing, null);
      const step = (now: number) => {
        if (!canContinue()) {
          cancel();
          return;
        }
        const elapsed = Math.min(duration, now - started);
        clock.currentTime = elapsed;
        const progress = timing.getComputedTiming().progress ?? 0;
        // Read the latest tail each frame while output continues to grow.
        place(from + (target() - from) * progress);
        frame = elapsed < duration ? requestAnimationFrame(step) : 0;
      };
      frame = requestAnimationFrame(step);
    },
  };
}
