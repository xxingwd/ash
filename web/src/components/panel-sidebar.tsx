import { IconButton } from './icon-button';
import { Tabs } from '@kobalte/core/tabs';
import { PanelRightClose } from 'lucide-solid';
import type { Component, JSX } from 'solid-js';
import { toggleSide } from '../layout';
import { closeDrawer } from '../overlays';
import { Drawer } from './drawer';
import { Icon } from './icon';

function PanelHeading(props: { children: JSX.Element }) {
  return <div class="workspace-panel-heading">{props.children}</div>;
}

/** Shared rail, drawer and tab chrome; each layout owns its content and selection. */
export function PanelSidebar(props: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  tabs: JSX.Element;
  children: JSX.Element;
  heading?: Component<{ children: JSX.Element }>;
}) {
  const Heading = props.heading ?? PanelHeading;
  return (
    <Drawer name="agents" class="right-rail workspace-rail" label={props.label}>
      <Tabs
        class="workspace-tabs"
        data-shortcut-scope="workspace"
        value={props.value}
        onChange={props.onChange}
      >
        <Heading>
          <Tabs.List class="workspace-tab-list" aria-label={`${props.label}视图`}>
            {props.tabs}
          </Tabs.List>
          <IconButton
            class="icon-button desktop-right-toggle"
            aria-label="折叠工作区侧栏"
            tooltip="折叠侧栏"
            onClick={() => toggleSide('right')}
          >
            <PanelRightClose />
          </IconButton>
          <IconButton
            class="icon-button drawer-close"
            data-close-drawer
            aria-label="关闭状态侧栏"
            tooltip="关闭侧栏"
            onClick={() => closeDrawer()}
          >
            <Icon name="close" />
          </IconButton>
        </Heading>
        {props.children}
      </Tabs>
    </Drawer>
  );
}
