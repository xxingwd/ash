import { Collapsible } from '@kobalte/core/collapsible';
import { createSignal, Show, type JSX } from 'solid-js';
import { readPreference, writePreference } from '../preferences';
import { Icon } from './icon';

function SessionCounts(props: { unread: number; running: number }) {
  return (
    <span class="session-counts">
      <Show when={props.unread}>
        <span>未读 {props.unread}</span>
      </Show>
      <Show when={props.running}>
        <span>运行 {props.running}</span>
      </Show>
    </span>
  );
}

/** Each surface owns its collapse preference; live facts never change that preference. */
export function SessionGroup(props: {
  preference: string;
  title: string;
  unread?: number;
  running?: number;
  children: JSX.Element;
  icon?: JSX.Element;
  action?: JSX.Element;
  headingMenu?: (heading: JSX.Element) => JSX.Element;
  onCollapse?: () => void;
}) {
  const [open, setOpen] = createSignal(readPreference(props.preference) !== '1');
  let trigger!: HTMLButtonElement;
  let content!: HTMLDivElement;
  const change = (value: boolean) => {
    if (!value) {
      if (content.contains(document.activeElement)) trigger.focus();
      props.onCollapse?.();
    }
    setOpen(value);
    writePreference(props.preference, value ? null : '1');
  };
  const heading = () => (
    <>
      <Collapsible.Trigger
        ref={trigger}
        class="session-group-heading"
        aria-label={`${open() ? '折叠' : '展开'}${props.title}`}
      >
        {props.icon}
        <span>{props.title}</span>
        <Icon name="chevron" class="group-chevron" />
        <Show when={props.unread || props.running}>
          <SessionCounts unread={props.unread ?? 0} running={props.running ?? 0} />
        </Show>
      </Collapsible.Trigger>
      {props.action}
    </>
  );
  return (
    <Collapsible as="section" class="session-group" open={open()} onOpenChange={change} forceMount>
      {props.headingMenu ? props.headingMenu(heading()) : heading()}
      <Collapsible.Content ref={content} hidden={!open()}>
        {props.children}
      </Collapsible.Content>
    </Collapsible>
  );
}
