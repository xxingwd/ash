import { Button } from '@kobalte/core/button';
import { splitProps, type JSX } from 'solid-js';
import { Tooltip, TooltipTrigger } from './tooltip';

// Explicit compatibility variants for the existing shared button skins. Tab and floating
// adapters keep their established host-owned presence/placement; arbitrary classes are layout only.
const variants = {
  icon: 'icon-button',
  action: 'step-action',
  copy: 'copy-button',
  tab: 'tab-close',
  floating: 'scroll-bottom',
} as const;

type IconButtonProps = Omit<JSX.ButtonHTMLAttributes<HTMLButtonElement>, 'title' | 'type'> & {
  type?: 'button' | 'reset' | 'submit';
  variant?: keyof typeof variants;
  /** Additive root layout hook; use variant, not class, to select a supported skin. */
  class?: string;
  'aria-label': string;
  tooltip?: string;
  portalMount?: () => HTMLElement | undefined;
};

/** Keeps the original button's attributes, handlers, children and ref on the trigger. */
export function IconButton(props: IconButtonProps) {
  const [local, button] = splitProps(props, ['tooltip', 'portalMount', 'class', 'variant']);
  return (
    <Tooltip
      content={local.tooltip ?? props['aria-label']}
      disabled={props.disabled}
      portalMount={local.portalMount}
    >
      <TooltipTrigger
        as={Button}
        {...button}
        class={`${variants[local.variant ?? 'icon']}${local.class ? ` ${local.class}` : ''}`}
      />
    </Tooltip>
  );
}
