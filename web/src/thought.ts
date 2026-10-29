export type ThoughtChoice = 'auto' | 'open' | 'closed';

/** Per-pane state survives message virtualization without changing shared facts. */
export type ThoughtReading = {
  choice: ThoughtChoice;
  top: number;
  following: boolean;
  startedAt: number;
};

/** A live thought follows; closing it sticks, and opening it after thinking sticks open. */
export function thoughtVisible(live: boolean, choice: ThoughtChoice) {
  return choice === 'open' || (live && choice === 'auto');
}

export function thoughtChoice(live: boolean, opened: boolean): ThoughtChoice {
  if (opened) return live ? 'auto' : 'open';
  return live ? 'closed' : 'auto';
}
