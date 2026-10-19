export type ThemeVariant = 'light' | 'dark';
export interface ThemeConfig {
  variant: ThemeVariant;
  theme: {
    surface: string;
    ink: string;
    accent: string;
    contrast: number;
    semanticColors: {
      thinking: string;
      tool: string;
      skill: string;
      diffAdded: string;
      diffRemoved: string;
      success: string;
      error: string;
      warning: string;
    };
  };
}

export const defaultThemes: Record<ThemeVariant, ThemeConfig> = {
  light: {
    variant: 'light',
    theme: {
      surface: '#fcfcfb',
      ink: '#242424',
      accent: '#525252',
      contrast: 45,
      semanticColors: {
        thinking: '#6b6b76',
        tool: '#555560',
        skill: '#695b8c',
        diffAdded: '#33734b',
        diffRemoved: '#b54b50',
        success: '#216c48',
        error: '#b22d35',
        warning: '#825516',
      },
    },
  },
  dark: {
    variant: 'dark',
    theme: {
      surface: '#171717',
      ink: '#e7e7e5',
      accent: '#c7c7c4',
      contrast: 45,
      semanticColors: {
        thinking: '#a0a0ac',
        tool: '#b8b8c2',
        skill: '#b5a4d3',
        diffAdded: '#8ac9a6',
        diffRemoved: '#e3999d',
        success: '#8ac9a6',
        error: '#f098a1',
        warning: '#e4bb7b',
      },
    },
  },
};

const rgb = (hex: string) => [1, 3, 5].map((start) => parseInt(hex.slice(start, start + 2), 16));
export function mixColor(foreground: string, background: string, amount: number): string {
  const front = rgb(foreground),
    back = rgb(background);
  return (
    '#' +
    front
      .map((value, i) =>
        Math.round(value * amount + back[i] * (1 - amount))
          .toString(16)
          .padStart(2, '0'),
      )
      .join('')
  );
}
export function contrastRatio(a: string, b: string): number {
  const luminance = (hex: string) =>
    rgb(hex)
      .map((value) => {
        const channel = value / 255;
        return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
      })
      .reduce((sum, value, i) => sum + value * [0.2126, 0.7152, 0.0722][i], 0);
  const x = luminance(a),
    y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

export function themeTokens(config: ThemeConfig): Record<string, string> {
  const { surface, ink, accent, contrast, semanticColors: semantic } = config.theme;
  const panel = mixColor(ink, surface, 0.028);
  // Secondary text stays readable on both the canvas and raised surfaces.
  const readable = (color: string) => {
    for (let amount = 0; amount <= 1; amount += 0.05) {
      const candidate = mixColor(ink, color, amount);
      if (Math.min(contrastRatio(candidate, surface), contrastRatio(candidate, panel)) >= 4.5)
        return candidate;
    }
    return ink;
  };
  const tone = (amount: number) => readable(mixColor(ink, surface, amount + (contrast - 45) / 500));
  return {
    '--canvas': surface,
    '--surface': panel,
    '--surface-2': mixColor(ink, surface, 0.065),
    '--surface-3': mixColor(ink, surface, 0.105),
    '--line': mixColor(ink, surface, 0.1),
    '--line-strong': mixColor(ink, surface, 0.22),
    '--text': ink,
    '--muted': tone(0.64),
    '--subtle': tone(0.54),
    '--quiet': tone(0.48),
    '--accent': readable(accent),
    '--accent-strong': readable(mixColor(ink, accent, 0.3)),
    '--on-accent': contrastRatio(surface, readable(accent)) >= 4.5 ? surface : ink,
    '--accent-bg': mixColor(accent, surface, 0.09),
    '--thinking': readable(semantic.thinking),
    '--tool': readable(semantic.tool),
    '--skill': readable(semantic.skill),
    '--violet': readable(semantic.skill),
    '--violet-bg': mixColor(semantic.skill, surface, 0.1),
    '--diff-added': readable(semantic.diffAdded),
    '--diff-removed': readable(semantic.diffRemoved),
    '--success': readable(semantic.success),
    '--danger': readable(semantic.error),
    '--danger-bg': mixColor(semantic.error, surface, 0.08),
    '--amber': readable(semantic.warning),
    '--amber-bg': mixColor(semantic.warning, surface, 0.08),
    '--shadow': config.variant === 'light' ? '0 8px 28px rgb(0 0 0 / 12%)' : '0 8px 28px rgb(0 0 0 / 32%)',
  };
}
