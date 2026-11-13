export type FileIconKind = 'file' | 'code' | 'config' | 'text' | 'image' | 'archive';

/** Presentation only: classify the filename, never its parent directories. */
export function fileIconKind(path = ''): FileIconKind {
  const name = path.split(/[/\\]/).at(-1)?.toLowerCase() ?? '';
  if (
    /^(?:\.env(?:\..+)?|\.gitignore|\.gitattributes|\.editorconfig|\.?dockerignore|dockerfile(?:\..+)?|makefile|justfile|cargo\.lock|package-lock\.json|pnpm-lock\.yaml|yarn\.lock|bun\.lockb?)$/.test(
      name,
    ) ||
    /\.(?:jsonc?|ya?ml|toml|ini|conf|config|lock)$/.test(name)
  )
    return 'config';
  if (
    /\.(?:rs|[cm]?[jt]sx?|py|sh|bash|zsh|fish|go|c|h|cpp|hpp|cc|cs|java|kt|swift|rb|php|vue|svelte|html?|css|scss|sass|less|sql)$/.test(
      name,
    )
  )
    return 'code';
  if (
    /\.(?:mdx?|markdown|txt|rst|log|pdf|docx?|rtf)$/.test(name) ||
    /^(?:readme|license|licence|changelog|notice)$/.test(name)
  )
    return 'text';
  if (/\.(?:svg|png|jpe?g|gif|webp|avif|ico|bmp|tiff?)$/.test(name)) return 'image';
  if (/\.(?:zip|tar|gz|bz2|xz|zst|7z|rar|tgz)$/.test(name)) return 'archive';
  return 'file';
}
