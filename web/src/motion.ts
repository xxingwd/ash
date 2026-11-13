/** Read the same motion contract used by CSS; native animations must honor reduced motion too. */
export function motionOptions(host: HTMLElement) {
  const style = getComputedStyle(host);
  const value = style.getPropertyValue('--motion-normal').trim();
  const duration = parseFloat(value) * (value.endsWith('ms') ? 1 : 1000);
  return {
    duration: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : duration,
    easing: style.getPropertyValue('--motion-ease-enter').trim(),
  };
}
