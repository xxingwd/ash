import { fileURLToPath } from 'node:url';

const file = (path) => fileURLToPath(new URL(path, import.meta.url));
const styles = file('./src/styles.css');
const workspace = file('./src/workspace.css');

// These are declaration-level exceptions, not ignored files or selectors. Each
// entry fixes file + selector + property + value + enclosing at-rule (if any).
// The regression suite verifies these boundaries through stylelint.lint.
export default {
  plugins: ['./lint/style-rules.js'],
  ignoreDisables: true,
  reportDescriptionlessDisables: true,
  reportInvalidScopeDisables: true,
  reportNeedlessDisables: true,
  rules: {
    'annotation-no-unknown': true,
    'at-rule-no-unknown': true,
    'block-no-empty': true,
    'color-no-invalid-hex': true,
    'custom-property-no-missing-var-function': true,
    'declaration-block-no-duplicate-custom-properties': true,
    'declaration-block-no-duplicate-properties': [
      true,
      { ignore: ['consecutive-duplicates-with-different-values'] },
    ],
    'declaration-block-no-shorthand-property-overrides': true,
    'declaration-property-value-no-unknown': true,
    'font-family-no-duplicate-names': true,
    'font-family-no-missing-generic-family-keyword': true,
    'function-calc-no-unspaced-operator': true,
    'function-no-unknown': true,
    'keyframe-block-no-duplicate-selectors': true,
    'keyframe-declaration-no-important': true,
    'media-feature-name-no-unknown': true,
    'media-query-no-invalid': true,
    'named-grid-areas-no-invalid': true,
    'no-duplicate-at-import-rules': true,
    'no-invalid-double-slash-comments': true,
    'no-invalid-position-at-import-rule': true,
    'no-irregular-whitespace': true,
    'property-no-unknown': true,
    'selector-pseudo-class-no-unknown': [true, { ignorePseudoClasses: ['global', 'local'] }],
    'selector-pseudo-element-no-unknown': true,
    'selector-type-no-unknown': true,
    'string-no-newline': true,
    'unit-no-unknown': true,
    'ash/theme-colors': [
      true,
      {
        // Theme owners may define literal tokens, not literal component declarations.
        tokenDefinitions: [
          { file: styles, selectors: [':root', ":root[data-theme='light']", ":root[data-theme='dark']"] },
        ],
        exceptions: [
          // Truncation owners: alpha masks describe geometry, not theme foreground.
          {
            file: styles,
            selector: '.tool-summary-text',
            prop: 'mask-image',
            value: 'linear-gradient(to right, #000 calc(100% - 0.55em), transparent)',
          },
          {
            file: file('./src/components/sidebar.module.css'),
            selector: ':where(.root) :global(.session-title)',
            prop: 'mask-image',
            value: 'linear-gradient(to right, #000 calc(100% - 1.5em), transparent)',
          },
          // Dialog/drawer owner: neutral translucent scrim over either theme.
          {
            file: styles,
            selector: '.dialog-overlay, .drawer-backdrop',
            prop: 'background',
            value: 'rgb(0 0 0 / 40%)',
          },
          // External document owner: iframe canvas stays white independently of app
          // theme; the embedded page, not Ash, owns its rendering/theme contract.
          { file: workspace, selector: '.web-preview', prop: 'background', value: 'white' },
        ],
      },
    ],
    'ash/no-important': [
      true,
      {
        exceptions: [
          // Global visibility/accessibility contract must beat component display.
          { file: styles, selector: '.hidden, [hidden]', prop: 'display', value: 'none' },
          // Accessibility owner: suppress motion even when a component declares it.
          ...['animation', 'transition', 'scroll-behavior'].map((prop) => ({
            file: styles,
            selector: '*, *::before, *::after',
            prop,
            value: prop === 'scroll-behavior' ? 'auto' : 'none',
            within: '@media (prefers-reduced-motion: reduce)',
          })),
          // Workspace drag owner must override child cursor/selection until release.
          ...[
            ['panels', 'col'],
            ['terminal', 'row'],
          ].flatMap(([target, axis]) => [
            {
              file: workspace,
              selector: `.resizing-${target}, .resizing-${target} *`,
              prop: 'cursor',
              value: `${axis}-resize`,
            },
            {
              file: workspace,
              selector: `.resizing-${target}, .resizing-${target} *`,
              prop: 'user-select',
              value: 'none',
            },
          ]),
        ],
      },
    ],
  },
  overrides: [{ files: ['**/*.module.css'], rules: { 'selector-max-id': 0 } }],
};
