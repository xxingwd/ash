/** Ash's compact A mark, shared by navigation, empty states and assistant messages. */
export function AshLogo(props: { class?: string }) {
  return (
    <svg class={`ash-logo ${props.class ?? ''}`} viewBox="0 0 32 32" aria-hidden="true">
      <path d="M14 3h5l11 26h-7l-2-5H10l-2 5H2L14 3Zm1.7 8L12 19h7.3l-3.6-8Z" fill-rule="evenodd" />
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
