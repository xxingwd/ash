import { Button } from '@kobalte/core/button';
import { splitProps, type JSX } from 'solid-js';
import { Tooltip, TooltipTrigger } from './tooltip';

type IconButtonProps = Omit<JSX.ButtonHTMLAttributes<HTMLButtonElement>, 'title' | 'type'> & {
  type?: 'button' | 'reset' | 'submit';
  'aria-label': string;
  tooltip?: string;
  portalMount?: () => HTMLElement | undefined;
};

/** Keeps the original button's attributes, handlers, children and ref on the trigger. */
export function IconButton(props: IconButtonProps) {
  const [local, button] = splitProps(props, ['tooltip', 'portalMount']);
  return (
    <Tooltip
      content={local.tooltip ?? props['aria-label']}
      disabled={props.disabled}
      portalMount={local.portalMount}
    >
      <TooltipTrigger as={Button} {...button} />
    </Tooltip>
  );
}
