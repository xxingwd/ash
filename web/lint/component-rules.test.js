import { resolve } from 'node:path';
import { describe, it } from 'node:test';
import { RuleTester } from 'vite-plus/lint/plugins-dev';
import plugin from './component-rules.js';

RuleTester.describe = describe;
RuleTester.it = it;
const tester = new RuleTester({ languageOptions: { parserOptions: { ecmaFeatures: { jsx: true } } } });
const component = resolve('src/components/icon-button.tsx');

tester.run('ash/private-styles', plugin.rules['private-styles'], {
  valid: [
    { filename: component, code: "import styles from './icon-button.module.css';" },
    { filename: component, code: "import './legacy.css';" },
  ],
  invalid: [
    {
      filename: component,
      code: "import styles from './tooltip.module.css';",
      errors: [{ messageId: 'private' }],
    },
    {
      filename: component,
      code: "import styles from '../other/icon-button.module.css';",
      errors: [{ messageId: 'private' }],
    },
    {
      filename: component,
      code: "import styles from './icon-button.module.css?inline';",
      errors: [{ messageId: 'private' }],
    },
  ],
});

tester.run('ash/control-boundary', plugin.rules['control-boundary'], {
  valid: [
    { filename: component, code: "import { Tooltip } from './tooltip';" },
    { filename: component, code: "import styles from './icon-button.module.css';" },
    { filename: component, code: "import { Button } from '@kobalte/core/button';" },
    {
      filename: '/project/src/components/scroll-area.tsx',
      code: "import { assignScroll } from '../reading';",
    },
    { filename: '/project/src/components/conversation.tsx', code: "import { ui } from '../store';" },
  ],
  invalid: [
    { filename: component, code: "import { ui } from '../store';", errors: [{ messageId: 'boundary' }] },
    {
      filename: component,
      code: "import { Conversation } from './conversation';",
      errors: [{ messageId: 'boundary' }],
    },
    { filename: component, code: "import './legacy.css';", errors: [{ messageId: 'boundary' }] },
  ],
});

tester.run('ash/inline-appearance', plugin.rules['inline-appearance'], {
  valid: [
    { filename: component, code: 'const view = <div style={{ width: `${width()}px` }} />;' },
    { filename: component, code: 'const view = <div style={{ "--left-width": `${width()}px` }} />;' },
    { filename: component, code: 'const view = <DiffViewer style={split() ? "split" : "unified"} />;' },
    {
      filename: '/project/src/components/file-tree.tsx',
      code: 'const view = <Button style={{ "padding-inline-start": `${depth() * 12}px` }} />;',
    },
  ],
  invalid: [
    {
      filename: component,
      code: 'const view = <Button style={{ color: "red" }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <Button style="color:red" />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <button style={{ color: "red" }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style="color:red" />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ height: "29px" }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ width: `29px` }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ "--button-color": color() }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ ...skin }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={skin} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ "padding-inline-start": `${depth() * 12}px` }} />;',
      errors: [{ messageId: 'appearance' }],
    },
    {
      filename: component,
      code: 'const view = <div style={{ [property]: value() }} />;',
      errors: [{ messageId: 'appearance' }],
    },
  ],
});
