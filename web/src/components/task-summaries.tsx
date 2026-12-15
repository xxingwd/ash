import { createMemo, For, type Accessor } from 'solid-js';
import type { TaskSummary } from '../session-wire';
import styles from './task-summaries.module.css';

const phase = {
  queued: '等待中',
  running: '运行中',
  finished: '已完成',
  failed: '失败',
  cancelled: '已取消',
  interrupted: '已中断',
} satisfies Record<TaskSummary['phase'], string>;

export function TaskSummaries(props: { tasks: Accessor<readonly TaskSummary[]> }) {
  const byId = createMemo(() => new Map(props.tasks().map((task) => [task.id, task])));
  return (
    <section class={styles.section} aria-label="后台任务">
      <header>后台任务</header>
      <ul class={styles.list}>
        <For each={[...byId().keys()]}>
          {(id) => {
            const task = () => byId().get(id)!;
            return (
              <li class={styles.row}>
                <span>{task().title}</span>
                <small class={styles.phase}>{phase[task().phase]}</small>
              </li>
            );
          }}
        </For>
      </ul>
    </section>
  );
}
