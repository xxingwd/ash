/// <reference types="vite/client" />
/** @jsxImportSource solid-js */
import { render } from 'solid-js/web';
import { Button } from '@kobalte/core/button';
import { FileTree } from '../src/components/file-tree';
import { Markdown } from '../src/components/markdown';
import { ResourceBrowser } from '../src/components/resource-browser';
import { selectTextScale } from '../src/fonts';
import { createWorkspace, panelDescription } from '../src/panels';
import { createBrowserState } from '../src/panel-state';
import { WorkspaceContext } from '../src/workspace-context';
import '../src/styles.css';
import '../src/workspace.css';

const rows = Array.from({ length: 500 }, (_, index) => ({
  name: `entry-${index}`,
  path: `entry-${index}`,
  directory: false,
  symlink: false,
  depth: 0,
  expanded: false,
}));
const workspace = createWorkspace(() => null);
const browser = createBrowserState();

render(
  () => (
    <>
      <section id="resource-fixture">
        <ResourceBrowser
          name="files"
          browser={browser}
          active
          title="Fixture files"
          empty="Empty detail"
          navigation={<FileTree rows={rows} label="Fixture tree" onToggle={() => {}} onOpen={() => {}} />}
        />
      </section>
      <Button onClick={() => selectTextScale(125)}>125%</Button>
      <Markdown text="[Unbound link](https://example.invalid/unbound)" />
      <WorkspaceContext.Provider value={() => workspace}>
        <Markdown text="[Bound link](https://example.invalid/bound)" />
        <output>
          {workspace
            .panels()
            .filter((panel) => panel.spec.kind === 'web')
            .map(panelDescription)}
        </output>
      </WorkspaceContext.Provider>
    </>
  ),
  document.getElementById('root')!,
);
