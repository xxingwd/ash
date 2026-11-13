import { createEffect, createSignal, on, onCleanup } from 'solid-js';
import { actions } from '../actions';
import { errorDetails } from '../api';
import { toast } from './feedback';
import { Icon } from './icon';
import { IconButton } from './icon-button';
import styles from './copy-button.module.css';

const confirmationMs = 1500;

export function StepCopyButton(props: { text: string | (() => Promise<string>) }) {
  const [copied, setCopied] = createSignal(false);
  let attempt = 0;
  let reset: number | undefined;

  function cancel() {
    attempt++;
    window.clearTimeout(reset);
  }
  onCleanup(cancel);
  createEffect(
    on(
      () => props.text,
      () => {
        cancel();
        setCopied(false);
      },
      { defer: true },
    ),
  );

  async function copy() {
    const current = ++attempt;
    let success = false;
    try {
      const source = props.text;
      const text = typeof source === 'string' ? source : await source();
      if (current !== attempt) return;
      success = await actions.copyText(text);
    } catch (error) {
      if (current === attempt) toast(errorDetails(error).message);
    }
    if (current !== attempt) return;
    window.clearTimeout(reset);
    setCopied(success);
    if (success) reset = window.setTimeout(() => setCopied(false), confirmationMs);
  }

  return (
    <IconButton variant="action" aria-label="复制" onClick={copy}>
      <Icon name={copied() ? 'check' : 'copy'} class={copied() ? styles.confirmed : undefined} />
    </IconButton>
  );
}
