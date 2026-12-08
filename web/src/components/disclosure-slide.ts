import { createEffect, createSignal, onCleanup, type Accessor } from 'solid-js';
import { motionOptions } from '../motion';

/** Animate an explicit disclosure change without replacing its content or delaying its logical state. */
export function createDisclosureSlide(
  element: () => HTMLElement,
  open: Accessor<boolean>,
  ready: Accessor<boolean>,
) {
  const [waiting, setWaiting] = createSignal(false);
  const [exiting, setExiting] = createSignal(false);
  let current: { animation: Animation; from: number; to: number } | undefined;
  const cancel = () => {
    current?.animation.cancel();
    current = undefined;
    setExiting(false);
  };
  onCleanup(cancel);
  function play(opening: boolean) {
    const node = element();
    const progress = current?.animation.effect?.getComputedTiming().progress;
    const from =
      current && progress != null ? current.from + (current.to - current.from) * progress : opening ? 0 : 1;
    cancel();
    const options = motionOptions(node, !opening);
    const to = Number(opening);
    if (!options.duration || from === to) return;
    // Fractional tracks keep the endpoint at the natural height as async rows arrive.
    const animation = node.animate(
      [from, to].map((fraction) => ({ gridTemplateRows: `${fraction}fr`, overflow: 'clip' })),
      { ...options, duration: options.duration * Math.abs(to - from), fill: 'both' },
    );
    current = { animation, from, to };
    setExiting(!opening);
    const finish = () => {
      if (current?.animation === animation) cancel();
    };
    void animation.finished.then(finish, finish);
  }
  createEffect(() => {
    if (!waiting()) return;
    if (!open()) setWaiting(false);
    else if (ready()) {
      setWaiting(false);
      play(true);
    }
  });
  return {
    exiting,
    play(opening: boolean) {
      const defer = opening && !ready();
      setWaiting(defer);
      if (!defer) play(opening);
    },
  };
}
