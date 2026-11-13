export function createStyleRules(stylelint) {
  const { checkAgainstRule, report, validateOptions } = stylelint.utils;
  const normalize = (value) => value.replace(/\s+/g, ' ').trim();
  const enclosingRules = (node) => {
    const rules = [];
    for (let parent = node.parent; parent; parent = parent.parent) {
      if (parent.type === 'atrule') rules.unshift(`@${parent.name} ${normalize(parent.params)}`);
    }
    return rules.join(' > ');
  };
  const matches = (decl, exception) =>
    decl.source.input.file === exception.file &&
    decl.parent.type === 'rule' &&
    normalize(decl.parent.selector) === exception.selector &&
    decl.prop === exception.prop &&
    normalize(decl.value) === exception.value &&
    enclosingRules(decl) === (exception.within ?? '');

  // Reuse Stylelint's parsers and complete named-color vocabulary, rather than
  // approximating CSS values with a hex/function regex. Only registered AST
  // declarations are removed from the copy checked by the underlying rules.
  function policy(name, checks, isToken = () => false) {
    const ruleName = `ash/${name}`;
    const rule =
      (enabled, options = {}) =>
      async (root, result) => {
        if (!validateOptions(result, ruleName, { actual: enabled, possible: [true] })) return;
        const checked = root.clone();
        checked.walkDecls((decl) => {
          if (isToken(decl, options) || (options.exceptions ?? []).some((entry) => matches(decl, entry))) {
            decl.remove();
          }
        });
        for (const [builtin, settings] of checks) {
          await checkAgainstRule(
            { ruleName: builtin, ruleSettings: settings, root: checked, result },
            (warning) => {
              report({
                result,
                ruleName,
                node: warning.node,
                message: warning.text.replace(` (${builtin})`, ''),
                start: { line: warning.line, column: warning.column },
                end: { line: warning.endLine, column: warning.endColumn },
              });
            },
          );
        }
      };
    rule.ruleName = ruleName;
    return stylelint.createPlugin(ruleName, rule);
  }

  return [
    policy('no-important', [['declaration-no-important', true]]),
    policy(
      'theme-colors',
      [
        ['color-no-hex', true],
        ['color-named', 'never'],
        ['function-disallowed-list', [/^(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color|device-cmyk)$/i]],
      ],
      (decl, options) =>
        decl.prop.startsWith('--') &&
        decl.parent.type === 'rule' &&
        enclosingRules(decl) === '' &&
        (options.tokenDefinitions ?? []).some(
          (owner) =>
            decl.source.input.file === owner.file &&
            owner.selectors.includes(normalize(decl.parent.selector)),
        ),
    ),
  ];
}
