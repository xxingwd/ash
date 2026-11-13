import { test } from 'vite-plus/test';
import assert from 'node:assert/strict';
import { contrastRatio, defaultThemes, themeTokens } from './theme-config';

test('defines a neutral light palette with distinct semantic colors', () => {
  const { theme } = defaultThemes.light;
  assert.equal(theme.surface, '#fcfcfb');
  assert.equal(theme.ink, '#242424');
  assert.equal(theme.accent, '#525252');
  assert.deepEqual(
    [theme.semanticColors.diffAdded, theme.semanticColors.diffRemoved, theme.semanticColors.skill],
    ['#33734b', '#b54b50', '#695b8c'],
  );
});

test('secondary, thinking and semantic text stays readable in light and dark themes', () => {
  for (const config of Object.values(defaultThemes)) {
    const tokens = themeTokens(config);
    for (const foreground of [
      '--muted',
      '--subtle',
      '--quiet',
      '--thinking',
      '--tool',
      '--skill',
      '--diff-added',
      '--diff-removed',
    ]) {
      for (const background of ['--canvas', '--surface'])
        assert.ok(
          contrastRatio(tokens[foreground], tokens[background]) >= 4.5,
          `${config.variant} ${foreground} on ${background}`,
        );
    }
    assert.notEqual(tokens['--thinking'], tokens['--text']);
    assert.ok(contrastRatio(tokens['--accent'], tokens['--on-accent']) >= 4.5);
  }
});

test('adjusts overly faint thinking colors while preserving readable ones', () => {
  const config = {
    ...defaultThemes.light,
    theme: {
      ...defaultThemes.light.theme,
      semanticColors: { ...defaultThemes.light.theme.semanticColors, thinking: '#fafafa' },
    },
  };
  const tokens = themeTokens(config);
  assert.notEqual(tokens['--thinking'], '#fafafa');
  assert.ok(contrastRatio(tokens['--thinking'], tokens['--surface']) >= 4.5);
  assert.equal(
    themeTokens(defaultThemes.dark)['--thinking'],
    defaultThemes.dark.theme.semanticColors.thinking,
  );
});
