import type { JSX } from 'solid-js';

export function ResourceHeader(props: { children: JSX.Element; actions?: JSX.Element }) {
  return (
    <div class="resource-toolbar">
      <div class="resource-heading">{props.children}</div>
      <div class="resource-actions">{props.actions}</div>
    </div>
  );
}
