import type { MessageResult } from './protocol';

export function resultLabel(result?: MessageResult): string {
  switch (result?.kind) {
    case 'failed':
      return `Failed: ${result.error}`;
    case 'cancelled':
      return 'Cancel';
    case 'interrupted':
      return 'Interrupted';
    case 'truncated':
      return 'Truncated';
    case 'stopped':
      return result.reason === 'max_tokens' ? 'Limit reached' : 'Worked';
    case 'yielded':
      return 'Worked';
    case 'preserved':
      return 'History prefix';
    case undefined:
      return '';
  }
}
