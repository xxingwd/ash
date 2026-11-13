export const fontGroups = [
  {
    id: 'english',
    label: '英文字体',
    default: ['inter'],
    choices: [
      { id: 'cascadia', label: 'Cascadia Code', family: '"Cascadia Code"' },
      { id: 'inter', label: 'Inter', family: 'Inter' },
      { id: 'consolas', label: 'Consolas', family: 'Consolas' },
      { id: 'jetbrains', label: 'JetBrains Mono', family: '"JetBrains Mono"' },
    ],
  },
  {
    id: 'chinese',
    label: '中文字体',
    default: ['pingfang', 'yahei', 'noto'],
    choices: [
      { id: 'yahei', label: '微软雅黑', family: '"Microsoft YaHei"' },
      { id: 'pingfang', label: '苹方', family: '"PingFang SC"' },
      { id: 'noto', label: '思源黑体', family: '"Noto Sans CJK SC", "Noto Sans SC"' },
      { id: 'wenkai', label: '霞鹜文楷', family: '"LXGW WenKai", "LXGW WenKai Mono"' },
    ],
  },
] as const;

export type FontGroup = (typeof fontGroups)[number]['id'];
export type FontPreferences = Record<FontGroup, string[]>;

export function fontSelection(group: FontGroup, ids: string[]) {
  const choices = fontGroups.find((item) => item.id === group)!.choices;
  return [...new Set(ids.filter((id) => choices.some((choice) => choice.id === id)))];
}

export function fontFamily(preferences: FontPreferences, inter = 'Inter') {
  const families = fontGroups.flatMap((group) =>
    preferences[group.id].flatMap((id) =>
      group.choices
        .filter((choice) => choice.id === id)
        .map((choice) => (choice.id === 'inter' ? inter : choice.family)),
    ),
  );
  return [...families, '-apple-system', 'BlinkMacSystemFont', '"Segoe UI"', 'sans-serif'].join(', ');
}

export function readFontPreferences(value: string | null): FontPreferences {
  let stored: unknown;
  try {
    stored = JSON.parse(value ?? 'null');
  } catch {
    stored = null;
  }
  return Object.fromEntries(
    fontGroups.map((group) => {
      const value =
        stored && typeof stored === 'object' ? (stored as Record<string, unknown>)[group.id] : null;
      const ids = Array.isArray(value) ? fontSelection(group.id, value) : [...group.default];
      return [group.id, ids];
    }),
  ) as FontPreferences;
}
