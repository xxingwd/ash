import { Button } from '@kobalte/core/button';
import { For, Show } from 'solid-js';
import { AshLogo } from './brand';
import { Icon } from './icon';
import { IconButton } from './icon-button';

export function WorkspaceWelcome(props: { bots?: boolean; openProject: () => void; search?: () => void }) {
  return (
    <div class="welcome">
      <AshLogo />
      <Show
        when={!props.bots}
        fallback={
          <>
            <h2>与 Bot 对话</h2>
            <p>从左侧菜单选择或新建 Bot，即可开始对话。</p>
          </>
        }
      >
        <h2>从一个想法开始</h2>
        <p>打开项目，和 Ash 一起把想法变成代码。</p>
        <div class="welcome-actions">
          <Button class="primary-button" onClick={() => props.openProject()}>
            <Icon name="folder" />
            打开项目
          </Button>
          <Show when={props.search}>
            {(search) => (
              <IconButton onClick={() => search()()} aria-label="搜索会话与命令" tooltip="搜索会话与命令">
                <Icon name="search" />
              </IconButton>
            )}
          </Show>
        </div>
      </Show>
    </div>
  );
}

const suggestions = [
  { icon: 'code', label: '了解项目', text: '帮我了解这个项目的结构和主要功能' },
  { icon: 'search', label: '排查问题', text: '检查这个项目，找出需要修复的问题' },
  { icon: 'pencil', label: '改进代码', text: '审查代码并提出具体的改进建议' },
] as const;

export function DraftWelcome(props: { disabled?: boolean; suggest: (text: string) => void }) {
  return (
    <div class="welcome draft-welcome">
      <AshLogo />
      <h2>想做点什么？</h2>
      <p>描述任务，剩下的交给 Ash。</p>
      <div class="suggestion-grid">
        <For each={suggestions}>
          {(suggestion) => (
            <Button
              class="suggestion"
              disabled={props.disabled}
              onClick={() => props.suggest(suggestion.text)}
            >
              <Icon name={suggestion.icon} />
              {suggestion.label}
            </Button>
          )}
        </For>
      </div>
    </div>
  );
}
