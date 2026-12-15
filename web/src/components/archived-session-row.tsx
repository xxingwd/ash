import type { JSX } from 'solid-js';
import './archived-session-row.css';

export function ArchivedSessionRow(props: {
  id: string;
  title: string;
  project: string;
  directory?: string;
  suffix?: string;
  children: JSX.Element;
}) {
  return (
    <li class="archived-session" data-session={props.id}>
      <div class="archived-session-info">
        <strong>{props.title}</strong>
        <span title={props.directory}>
          {props.project}
          {props.suffix}
        </span>
      </div>
      <div class="archived-session-actions">{props.children}</div>
    </li>
  );
}
