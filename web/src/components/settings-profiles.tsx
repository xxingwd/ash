import { Button } from '@kobalte/core/button';
import { Collapsible } from '@kobalte/core/collapsible';
import { createEffect, createSignal, For, on, Show } from 'solid-js';
import { createDelayedLoading } from '../delayed-loading';
import { loadBuiltinProfiles, useSettingsRequest, type BuiltinProfile } from '../settings-api';
import { SettingsDisclosureRow } from './settings-disclosure';
import styles from './settings-profiles.module.css';

export function ProfilesSettings(props: { active: boolean }) {
  const [profiles, setProfiles] = createSignal<BuiltinProfile[]>();
  const request = useSettingsRequest();
  const loading = createDelayedLoading(request.busy);
  async function load() {
    const result = await request.run(loadBuiltinProfiles);
    if (result) setProfiles(result.profiles);
  }
  createEffect(
    on(
      () => props.active,
      (active) => {
        if (active && !profiles()) void load();
      },
    ),
  );

  return (
    <div aria-busy={request.busy()}>
      <Show when={loading()}>
        <p class="settings-empty" role="status">
          正在读取内置 Profile…
        </p>
      </Show>
      <Show when={request.error()}>
        <p class="form-error" role="alert">
          {request.error()}
        </p>
        <Button class="secondary-button" type="button" onClick={() => void load()}>
          重试
        </Button>
      </Show>
      <Show when={profiles()}>
        {(entries) => (
          <ul class={styles.list} aria-label="内置 Profile">
            <For each={entries()} fallback={<li class="settings-empty">没有内置 Profile。</li>}>
              {(profile) => (
                <li>
                  <ProfileDisclosure profile={profile} />
                </li>
              )}
            </For>
          </ul>
        )}
      </Show>
    </div>
  );
}

function ProfileDisclosure(props: { profile: BuiltinProfile }) {
  return (
    <Collapsible>
      <SettingsDisclosureRow triggerClass="settings-item-trigger">
        <strong>{props.profile.name}</strong>
      </SettingsDisclosureRow>
      <Collapsible.Content>
        <dl class={styles.detail}>
          <div>
            <dt>描述</dt>
            <dd>{props.profile.description || '无'}</dd>
          </div>
          <div>
            <dt>指令</dt>
            <dd>{props.profile.instructions || '无'}</dd>
          </div>
          <div>
            <dt>工具</dt>
            <dd>{resourceList(props.profile.tools)}</dd>
          </div>
          <div>
            <dt>技能</dt>
            <dd>{resourceList(props.profile.skills)}</dd>
          </div>
          <div>
            <dt>MCP 服务</dt>
            <dd>{resourceList(props.profile.mcp_servers)}</dd>
          </div>
        </dl>
      </Collapsible.Content>
    </Collapsible>
  );
}

function resourceList(entries: string[] | null | undefined) {
  return entries == null ? '未指定' : entries.length ? entries.join('、') : '无（明确为空）';
}
