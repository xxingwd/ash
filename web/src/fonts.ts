import { createSignal } from 'solid-js';
import { readPreference, writePreference } from './preferences';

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

type FontGroup = (typeof fontGroups)[number]['id'];
type FontPreferences = Record<FontGroup, string[]>;
const key = 'ash.fonts';

function readFonts(): FontPreferences {
  let stored: unknown;
  try {
    stored = JSON.parse(readPreference(key) ?? 'null');
  } catch {
    stored = null;
  }
  return Object.fromEntries(
    fontGroups.map((group) => {
      const value =
        stored && typeof stored === 'object' ? (stored as Record<string, unknown>)[group.id] : null;
      const ids = Array.isArray(value)
        ? [...new Set(value.filter((id) => group.choices.some((choice) => choice.id === id)))]
        : [...group.default];
      return [group.id, ids];
    }),
  ) as FontPreferences;
}

const [fonts, setFonts] = createSignal<FontPreferences>(readFonts());
export { fonts };

function applyFonts() {
  const families = (id: FontGroup) => {
    const group = fontGroups.find((group) => group.id === id)!;
    return fonts()[id].flatMap((id) =>
      group.choices.filter((choice) => choice.id === id).map((choice) => choice.family),
    );
  };
  document.documentElement.style.setProperty(
    '--font-family',
    [
      ...families('english'),
      ...families('chinese'),
      '-apple-system',
      'BlinkMacSystemFont',
      '"Segoe UI"',
      'sans-serif',
    ].join(', '),
  );
  window.dispatchEvent(new Event('ash-font-change'));
}

export function selectFonts(group: FontGroup, ids: string[]) {
  const choices = fontGroups.find((item) => item.id === group)!.choices;
  setFonts((previous) => ({
    ...previous,
    [group]: [...new Set(ids.filter((id) => choices.some((choice) => choice.id === id)))],
  }));
  writePreference(key, JSON.stringify(fonts()));
  applyFonts();
}

window.addEventListener('storage', (event) => {
  if (event.key === key || event.key === null) {
    setFonts(readFonts());
    applyFonts();
  }
});
applyFonts();
