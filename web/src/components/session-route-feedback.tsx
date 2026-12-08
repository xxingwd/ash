import { A } from '@solidjs/router';
import { Button } from '@kobalte/core/button';
import { Show } from 'solid-js';
import { actions } from '../actions';
import { createDelayedLoading } from '../delayed-loading';
import type { SessionRouteStatus } from '../store';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import styles from './session-route-feedback.module.css';

export function SessionRouteFeedback(props: { kind: SessionRouteStatus['kind'] }) {
  const loading = createDelayedLoading(() => props.kind === 'loading');
  return (
    <ScrollArea>
      <div class={styles.state}>
        <Show
          when={props.kind !== 'loading'}
          fallback={
            <Show when={loading()}>
              <p class={styles.loading} role="status">
                <Spinner /> 正在加载会话…
              </p>
            </Show>
          }
        >
          <span class={styles.mark} aria-hidden="true">
            <Icon name="message" />
          </span>
          <div role="status" class={styles.copy}>
            <h2>{props.kind === 'missing' ? '会话不存在' : '会话加载失败'}</h2>
            <p>{props.kind === 'missing' ? '会话可能已被删除，或链接不再有效。' : '请检查连接后重试。'}</p>
          </div>
          <Show
            when={props.kind === 'error'}
            fallback={
              <A href="/" class="secondary-button">
                返回工作区
              </A>
            }
          >
            <Button class="secondary-button" onClick={actions.retrySessionRoute}>
              重试
            </Button>
          </Show>
        </Show>
      </div>
    </ScrollArea>
  );
}
