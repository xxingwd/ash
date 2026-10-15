import {
  ArrowDown,
  ArrowRight,
  Check,
  ChevronRight,
  CircleAlert,
  Code,
  FileText,
  Terminal,
  Copy,
  FolderOpen,
  Keyboard,
  Menu,
  MoreHorizontal,
  PanelRight,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Settings,
  Palette,
  Blocks,
  Cpu,
  Send,
  Sparkles,
  Square,
  X,
} from 'lucide-solid';
import type { Component } from 'solid-js';
const icons = {
  down: ArrowDown,
  right: ArrowRight,
  check: Check,
  chevron: ChevronRight,
  alert: CircleAlert,
  code: Code,
  file: FileText,
  terminal: Terminal,
  copy: Copy,
  folder: FolderOpen,
  keyboard: Keyboard,
  menu: Menu,
  more: MoreHorizontal,
  panel: PanelRight,
  pencil: Pencil,
  plus: Plus,
  refresh: RefreshCw,
  search: Search,
  settings: Settings,
  appearance: Palette,
  extensions: Blocks,
  models: Cpu,
  send: Send,
  spark: Sparkles,
  stop: Square,
  close: X,
};
export function Icon(props: { name: keyof typeof icons; class?: string }) {
  const Glyph: Component<{ class?: string; 'aria-hidden': true }> = icons[props.name];
  return <Glyph class={props.class} aria-hidden={true} />;
}
export function Spinner() {
  return <span class="loading-spinner" aria-hidden="true" />;
}
