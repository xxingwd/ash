import { Link } from '@kobalte/core/link';
import { For } from 'solid-js';
import { fileReference } from '../resource-target';
import { inspect } from '../inspector';

const references =
  /(https?:\/\/[^\s<>"')]+|(?:\.{0,2}\/|[\w.-]+\/)[^\s<>"')]+|[\w.-]+\.(?:rs|tsx?|jsx?|json|ya?ml|toml|md|txt|css|html|py|sh|lock)(?::\d+(?::\d+)?)?)/g;

export function ResourceText(props: { text: string; directory?: string }) {
  return (
    <For each={props.text.split(references)}>
      {(part) => {
        const url = /^https?:\/\//i.test(part);
        const file = props.directory ? fileReference(part) : undefined;
        return url || file ? (
          <Link
            class="resource-reference"
            href={url ? part : '#'}
            target={url ? '_blank' : undefined}
            rel={url ? 'noopener noreferrer' : undefined}
            onClick={(event) => {
              if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
              event.preventDefault();
              if (url) inspect({ kind: 'url', url: part });
              else if (file) inspect({ kind: 'file', directory: props.directory!, ...file });
            }}
          >
            {part}
          </Link>
        ) : (
          part
        );
      }}
    </For>
  );
}
