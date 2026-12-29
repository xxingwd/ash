import { basename, dirname, resolve } from 'node:path';
import { definePlugin, defineRule } from 'vite-plus/lint/plugins';

// Explicit primitives in the current flat component directory. New primitives must
// be classified here; this is not a claim that all components are classified.
const controls = new Set([
  'check-field',
  'form-field',
  'icon',
  'icon-button',
  'scroll-area',
  'select-field',
  'picker-search',
  'tooltip',
]);
const geometry = new Set([
  'width',
  'height',
  'min-width',
  'min-height',
  'max-width',
  'max-height',
  'top',
  'right',
  'bottom',
  'left',
  'transform',
  'margin-bottom', // ScrollArea compensates its measured native layout gap.
  '--left-width',
  '--right-width',
  '--navigation-size', // SplitPane applies the user-adjustable navigation width.
]);
const keyName = (node) => (node.type === 'Identifier' ? node.name : node.value);
const isStatic = (node) =>
  node.type === 'Literal' ||
  (node.type === 'TemplateLiteral' && node.expressions.length === 0) ||
  (node.type === 'UnaryExpression' && isStatic(node.argument));

const privateStyles = defineRule({
  meta: {
    messages: {
      private: 'Import only this component’s own CSS Module, not another component’s private styles.',
    },
  },
  create(context) {
    return {
      ImportDeclaration(node) {
        const source = node.source.value;
        if (!source.includes('.module.css')) return;
        const filename = context.filename;
        const own = resolve(dirname(filename), `${basename(filename).replace(/\.[^.]+$/, '')}.module.css`);
        if (resolve(dirname(filename), source) !== own) {
          context.report({ node, messageId: 'private' });
        }
      },
    };
  },
});

const controlBoundary = defineRule({
  meta: {
    messages: {
      boundary:
        'A shared control may import only other registered controls, its own styles, or the reading geometry helper.',
    },
  },
  create(context) {
    const filename = context.filename;
    if (!filename.replaceAll('\\', '/').includes('/src/components/')) return {};
    if (!controls.has(basename(filename, '.tsx'))) return {};
    return {
      ImportDeclaration(node) {
        const source = node.source.value;
        if (!source.startsWith('.')) return;
        const target = resolve(dirname(filename), source);
        const ownStyle = resolve(dirname(filename), `${basename(filename, '.tsx')}.module.css`);
        const sibling =
          dirname(target) === dirname(filename) && controls.has(basename(target).replace(/\.tsx$/, ''));
        const reading = target === resolve(dirname(filename), '../reading');
        if (target !== ownStyle && !sibling && !reading) {
          context.report({ node, messageId: 'boundary' });
        }
      },
    };
  },
});

const inlineAppearance = defineRule({
  meta: {
    messages: {
      appearance:
        'Use owned CSS and semantic variants. Inline DOM styles are restricted to explicit dynamic geometry properties.',
    },
  },
  create(context) {
    return {
      JSXAttribute(node) {
        if (node.name.name !== 'style') return;
        const tag = node.parent.name;
        const value = node.value?.type === 'JSXExpressionContainer' ? node.value.expression : node.value;
        // DiffViewer's style is a domain prop (split/unified), not DOM CSS.
        if (tag.type === 'JSXIdentifier' && tag.name === 'DiffViewer' && value?.type !== 'ObjectExpression')
          return;
        if (value?.type !== 'ObjectExpression') {
          context.report({ node, messageId: 'appearance' });
          return;
        }
        for (const property of value.properties) {
          // Virtual tree indentation is runtime depth geometry, not field padding.
          const treeIndent =
            context.filename.replaceAll('\\', '/').endsWith('/src/components/file-tree.tsx') &&
            property.type === 'Property' &&
            keyName(property.key) === 'padding-inline-start';
          if (
            property.type !== 'Property' ||
            property.computed ||
            (!geometry.has(keyName(property.key)) && !treeIndent) ||
            isStatic(property.value)
          ) {
            context.report({ node: property, messageId: 'appearance' });
          }
        }
      },
    };
  },
});

export default definePlugin({
  meta: { name: 'ash' },
  rules: {
    'private-styles': privateStyles,
    'control-boundary': controlBoundary,
    'inline-appearance': inlineAppearance,
  },
});
