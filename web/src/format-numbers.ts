const numberFormatter = new Intl.NumberFormat('en', {
  notation: 'compact',
  maximumFractionDigits: 1,
});

export function shortNumber(value = 0) {
  return numberFormatter.format(value).toLowerCase();
}

export function formatTokensPerSecond(outputTokens: number, generationMs: number) {
  if (!generationMs || !outputTokens) return '—';
  return ((outputTokens * 1000) / generationMs).toFixed(1);
}

export function formatDuration(milliseconds: number) {
  if (!Number.isFinite(milliseconds) || milliseconds < 0) return '';
  const seconds = Math.floor(milliseconds / 1000);
  const minutes = Math.floor(seconds / 60);
  if (minutes < 1) return `${seconds}s`;
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m ${seconds % 60}s`;
}
