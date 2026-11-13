import { Tooltip as KobalteTooltip, useTooltipContext } from '@kobalte/core/tooltip';
import { children, createMemo, type JSX } from 'solid-js';
import styles from './tooltip.module.css';

export { Trigger as TooltipTrigger } from '@kobalte/core/tooltip';

type TooltipProps = {
  content: string | undefined;
  disabled?: boolean;
  portalMount?: () => HTMLElement | undefined;
  children: JSX.Element;
};

/** Composes with the existing control, without introducing a wrapper DOM node. */
export function Tooltip(props: TooltipProps) {
  return (
    <KobalteTooltip
      disabled={props.disabled || !props.content}
      openDelay={500}
      closeDelay={100}
      placement="top"
      gutter={6}
    >
      <TooltipBody {...props} />
    </KobalteTooltip>
  );
}

function TooltipBody(props: TooltipProps) {
  const context = useTooltipContext();
  const trigger = children(() => props.children);
  const mount = createMemo<HTMLElement | undefined>((previous) => {
    // Presence keeps the portal alive during exit; retain its positioning context until it unmounts.
    if (!context.isOpen()) return context.contentPresent() ? previous : undefined;
    // Drawers move existing controls: resolve their current modal when opening, not at mount.
    const element = trigger.toArray().find((node): node is HTMLElement => node instanceof HTMLElement);
    return props.portalMount?.() ?? element?.closest<HTMLElement>('[role="dialog"]') ?? undefined;
  });
  return (
    <>
      {trigger()}
      <KobalteTooltip.Portal mount={mount()}>
        <KobalteTooltip.Content class={styles.content}>{props.content}</KobalteTooltip.Content>
      </KobalteTooltip.Portal>
    </>
  );
}
