import { Show, type JSX } from 'solid-js';
import { SidebarToggle } from './sidebar-toggle';

/** Shared header chrome; the conversation supplies its title and available actions. */
export function ConversationHeaderFrame(props: {
  shell?: boolean;
  sidePanel?: boolean;
  project?: string;
  directory?: string;
  title: string;
  projectId?: string;
  titleId?: string;
  children?: JSX.Element;
}) {
  return (
    <header class="conversation-header">
      <Show when={props.shell !== false}>
        <SidebarToggle side="left" />
      </Show>
      <div class="conversation-heading">
        <span id={props.projectId} class="header-project" title={props.directory || ''}>
          {props.project}
        </span>
        <span class="header-separator" aria-hidden="true">
          /
        </span>
        <h1 id={props.titleId} class="conversation-title" title={props.title}>
          {props.title}
        </h1>
      </div>
      {props.children}
      <Show when={props.shell !== false}>
        <SidebarToggle side="right" disabled={!props.sidePanel} />
      </Show>
    </header>
  );
}
