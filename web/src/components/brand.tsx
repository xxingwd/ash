/** Ash's compact A mark, shared by navigation, empty states and assistant messages. */
export function AshLogo(props: { class?: string }) {
  return (
    <svg class={`ash-logo ${props.class ?? ''}`} viewBox="0 0 32 32" aria-hidden="true">
      <use href="/favicon.svg#ash-mark" />
    </svg>
  );
}
export function Brand() {
  return (
    <span class="brand" aria-label="Ash">
      <AshLogo />
      <span class="brand-name">Ash</span>
    </span>
  );
}
