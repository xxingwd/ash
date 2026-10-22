import { createSignal } from 'solid-js';
import { readPreference, writePreference } from './store';

/** Display density is a local view preference and may be revised without changing messages. */
export type Density = 'concise' | 'detailed';
const storageKey = 'ash.transcript-density';

const [density, setDensity] = createSignal<Density>(
  readPreference(storageKey) === 'concise' ? 'concise' : 'detailed',
);
export function transcriptDensity() {
  return density();
}
export function selectDensity(value: Density) {
  setDensity(value);
  writePreference(storageKey, value);
}
