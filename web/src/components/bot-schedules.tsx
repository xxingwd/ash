import { createDelayedLoading } from '../delayed-loading';
import { Button } from '@kobalte/core/button';
import { TextField } from '@kobalte/core/text-field';
import { createEffect, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { errorDetails } from '../api';
import {
  deleteSchedule,
  loadRun,
  loadRuns,
  loadSchedules,
  saveSchedule,
  type RunDetail,
  type RunSummary,
  type Schedule,
  type ScheduleConfig,
} from '../schedules-api';
import { CheckField } from './check-field';
import { FormField } from './form-field';
import { SelectField } from './select-field';
import styles from './bot-schedules.module.css';

const statuses: Record<RunSummary['status'], string> = {
  running: '运行中',
  succeeded: '成功',
  failed: '失败',
  timed_out: '超时',
  cancelled: '已取消',
  interrupted: '已中断',
};
const notifications: Record<RunSummary['notification'], string> = {
  none: '未请求通知',
  no_eligible_output: '无合格输出',
  queued: '已入队',
  coalesced: '已合并',
  suppressed: '已抑制',
  unknown: '未知',
};
const time = (value: number) => new Date(value).toLocaleString();

function History(props: { botId: string; schedule: Schedule; observe?: () => string | undefined }) {
  const lifetime = new AbortController();
  onCleanup(() => lifetime.abort());
  const [runs, setRuns] = createSignal<RunSummary[]>([]);
  const [next, setNext] = createSignal<number | null>(null);
  const [loaded, setLoaded] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal('');
  const [detail, setDetail] = createSignal<RunDetail>();
  let requested: string | undefined;
  async function page(before: number | null, refresh = false) {
    if (busy()) return;
    setBusy(true);
    setError('');
    try {
      const result = await loadRuns(props.botId, props.schedule.id, before, lifetime.signal);
      lifetime.signal.throwIfAborted();
      if (refresh && loaded()) {
        const oldest = runs().at(-1)?.scheduled_at;
        const refreshed = [...result.runs];
        let cursor = result.next_before;
        // Re-read the shown range from the bounded ledger so pruning cannot leave stale rows.
        while (cursor !== null && oldest !== undefined && cursor > oldest) {
          const page = await loadRuns(props.botId, props.schedule.id, cursor, lifetime.signal);
          lifetime.signal.throwIfAborted();
          refreshed.push(...page.runs);
          cursor = page.next_before;
        }
        setRuns(refreshed);
        setNext(cursor);
        const selected = detail();
        if (selected && !refreshed.some((run) => run.scheduled_at === selected.scheduled_at))
          setDetail(undefined);
        else if (selected?.status === 'running') {
          const current = await loadRun(
            props.botId,
            props.schedule.id,
            selected.scheduled_at,
            lifetime.signal,
          );
          lifetime.signal.throwIfAborted();
          setDetail(current);
        }
      } else {
        setRuns((old) => (before === null ? result.runs : [...old, ...result.runs]));
        setNext(result.next_before);
      }
      setLoaded(true);
    } catch (cause) {
      if (!lifetime.signal.aborted) setError(errorDetails(cause).message);
    } finally {
      if (!lifetime.signal.aborted) setBusy(false);
    }
  }
  async function showRun(at: number) {
    if (busy()) return;
    setBusy(true);
    setError('');
    if (detail()?.scheduled_at !== at) setDetail(undefined);
    try {
      const result = await loadRun(props.botId, props.schedule.id, at, lifetime.signal);
      lifetime.signal.throwIfAborted();
      setDetail(result);
    } catch (cause) {
      if (!lifetime.signal.aborted) setError(errorDetails(cause).message);
    } finally {
      if (!lifetime.signal.aborted) setBusy(false);
    }
  }
  if (props.observe) {
    createEffect(() => {
      const version = props.observe!();
      if (version !== undefined && requested !== version && !busy()) {
        requested = version;
        void page(null, true);
      }
    });
  } else onMount(() => void page(null));
  return (
    <div class={styles.history}>
      <h3>运行历史 · {props.schedule.config.name}</h3>
      <Show when={loaded() && runs().length === 0}>
        <p>暂无运行记录。</p>
      </Show>
      <ul class={styles.list}>
        <For each={runs().map((run) => run.scheduled_at)}>
          {(at) => {
            const run = () => runs().find((entry) => entry.scheduled_at === at)!;
            return (
              <li class={styles.run}>
                <span>
                  {time(at)} · 动作：{statuses[run().status]} · 通知：
                  {notifications[run().notification]}
                </span>
                <Button class="text-button" disabled={busy()} onClick={() => void showRun(at)}>
                  查看输出
                </Button>
              </li>
            );
          }}
        </For>
      </ul>
      <Show when={next() !== null}>
        <Button class="secondary-button" disabled={busy()} onClick={() => void page(next())}>
          更早的运行
        </Button>
      </Show>
      <Show when={error()}>
        <p class="form-error" role="alert">
          {error()}{' '}
          <Show when={!loaded()}>
            <Button class="text-button" onClick={() => void page(null)}>
              重试
            </Button>
          </Show>
        </p>
      </Show>
      <Show when={detail()}>
        {(run) => (
          <div class={styles.output}>
            <strong>
              {time(run().scheduled_at)} · {statuses[run().status]}
            </strong>
            <p>通知：{notifications[run().notification]}（入队不代表 AI 已处理）</p>
            <Show when={run().exit_code != null}>
              <p>退出码：{run().exit_code}</p>
            </Show>
            <Show when={run().signal != null}>
              <p>信号：{run().signal}</p>
            </Show>
            <Show when={run().duration_ms != null}>
              <p>耗时：{run().duration_ms} ms</p>
            </Show>
            <Show when={run().error}>
              <p>错误：{run().error}</p>
            </Show>
            <div>stdout{run().stdout_truncated ? '（已截断）' : ''}</div>
            <pre>{run().stdout}</pre>
            <div>stderr{run().stderr_truncated ? '（已截断）' : ''}</div>
            <pre>{run().stderr}</pre>
          </div>
        )}
      </Show>
    </div>
  );
}

export function BotSchedules(props: { botId: string; observe?: () => string | undefined }) {
  const lifetime = new AbortController();
  onCleanup(() => lifetime.abort());
  const [schedules, setSchedules] = createSignal<Schedule[]>();
  const [reading, setReading] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const busy = () => reading() || saving();
  const [observed, setObserved] = createSignal<string>();
  const canWrite = () => !props.observe || (props.observe() !== undefined && props.observe() === observed());
  const visibleLoading = createDelayedLoading(() => busy() && !schedules());
  const [error, setError] = createSignal('');
  const [editing, setEditing] = createSignal<Schedule | null>();
  const [history, setHistory] = createSignal<Schedule>();
  const [deleting, setDeleting] = createSignal<Schedule>();
  const [name, setName] = createSignal('');
  const [interval, setInterval] = createSignal('300');
  const [enabled, setEnabled] = createSignal(true);
  const [kind, setKind] = createSignal<'prompt' | 'script'>('prompt');
  const [text, setText] = createSignal('');
  const [notify, setNotify] = createSignal<'none' | 'inject' | 'followup'>('none');
  const [timeout, setTimeoutValue] = createSignal('30');
  const [confirmed, setConfirmed] = createSignal(false);
  async function request(run: () => Promise<void>, read = false) {
    if (busy() || (props.observe && props.observe() === undefined) || (!read && !canWrite())) return;
    const setBusy = read ? setReading : setSaving;
    setBusy(true);
    setError('');
    try {
      await run();
    } catch (cause) {
      if (!lifetime.signal.aborted) setError(errorDetails(cause).message);
    } finally {
      if (!lifetime.signal.aborted) setBusy(false);
    }
  }
  let requested: string | undefined;
  const load = () =>
    request(async () => {
      const version = props.observe?.();
      requested = version;
      const result = await loadSchedules(props.botId, lifetime.signal);
      lifetime.signal.throwIfAborted();
      setSchedules(result.schedules);
      setObserved(version);
      const shown = history();
      if (shown && !result.schedules.some((schedule) => schedule.id === shown.id)) setHistory(undefined);
    }, true);
  if (props.observe) {
    createEffect(() => {
      const version = props.observe!();
      if (version !== undefined && version !== requested && !busy()) void load();
    });
  } else onMount(() => void load());
  function edit(schedule?: Schedule) {
    const config = schedule?.config;
    setEditing(schedule ?? null);
    setDeleting(undefined);
    setHistory(undefined);
    setError('');
    setName(config?.name ?? '');
    setInterval(String(config?.interval_seconds ?? 300));
    setEnabled(config?.enabled ?? true);
    setKind(config?.action.kind ?? 'prompt');
    setText(config ? (config.action.kind === 'prompt' ? config.action.prompt : config.action.script) : '');
    setNotify(config?.action.kind === 'script' ? config.action.notify : 'none');
    setTimeoutValue(
      config?.action.kind === 'script'
        ? config.action.timeout_seconds === null
          ? ''
          : String(config.action.timeout_seconds ?? 30)
        : '30',
    );
    setConfirmed(false);
  }
  function upsert(saved: Schedule) {
    setSchedules((old) =>
      old!.some((item) => item.id === saved.id)
        ? old!.map((item) => (item.id === saved.id ? saved : item))
        : [...old!, saved],
    );
  }
  function save(event: SubmitEvent) {
    event.preventDefault();
    const seconds = Number(interval());
    const timeoutSeconds = timeout() === '' ? null : Number(timeout());
    if (
      !name().trim() ||
      !text().trim() ||
      !Number.isInteger(seconds) ||
      seconds < 1 ||
      seconds > 4294967295 ||
      (kind() === 'script' &&
        (!confirmed() ||
          (timeoutSeconds !== null &&
            (!Number.isInteger(timeoutSeconds) || timeoutSeconds < 1 || timeoutSeconds > 4294967295))))
    ) {
      setError('请填写有效的名称、内容、间隔和超时，并确认脚本风险。');
      return;
    }
    const old = editing();
    const action: ScheduleConfig['action'] =
      kind() === 'prompt'
        ? { kind: 'prompt', prompt: text() }
        : {
            kind: 'script',
            script: text(),
            timeout_seconds: timeoutSeconds,
            notify: notify(),
          };
    const config = { name: name().trim(), interval_seconds: seconds, enabled: enabled(), action };
    void request(async () => {
      const saved = await saveSchedule(
        props.botId,
        config,
        old ?? undefined,
        action.kind === 'script' && confirmed(),
        lifetime.signal,
      );
      lifetime.signal.throwIfAborted();
      upsert(saved);
      setEditing(undefined);
    });
  }
  function toggle(schedule: Schedule) {
    if (!schedule.config.enabled && schedule.config.action.kind === 'script') {
      edit(schedule);
      setEnabled(true);
      return;
    }
    void request(async () => {
      const saved = await saveSchedule(
        props.botId,
        { ...schedule.config, enabled: !schedule.config.enabled },
        schedule,
        false,
        lifetime.signal,
      );
      lifetime.signal.throwIfAborted();
      upsert(saved);
    });
  }
  function remove(schedule: Schedule) {
    void request(async () => {
      await deleteSchedule(props.botId, schedule, lifetime.signal);
      lifetime.signal.throwIfAborted();
      setSchedules((old) => old!.filter((entry) => entry.id !== schedule.id));
      setDeleting(undefined);
      setHistory(undefined);
    });
  }
  return (
    <section class={styles.section} aria-label="定时任务">
      <div class={styles.heading}>
        <h2>定时任务</h2>
        <div class={styles.actions}>
          <Button class="secondary-button" disabled={!schedules() || busy()} onClick={() => void load()}>
            刷新任务
          </Button>
          <Button class="secondary-button" disabled={!schedules() || busy()} onClick={() => edit()}>
            添加任务
          </Button>
        </div>
      </div>
      <p class={styles.help}>提示词交给 AI；脚本由宿主账户直接执行，工作目录不是沙箱。</p>
      <Show
        when={schedules()}
        fallback={
          <Show when={visibleLoading()}>
            <p role="status">正在读取任务…</p>
          </Show>
        }
      >
        {(entries) => (
          <>
            <Show when={entries().length === 0}>
              <p class={styles.help}>暂无定时任务。</p>
            </Show>
            <ul class={styles.list}>
              <For each={entries().map((entry) => entry.id)}>
                {(id) => {
                  const entry = () => entries().find((item) => item.id === id)!;
                  return (
                    <li class={styles.schedule}>
                      <div>
                        <strong>{entry().config.name}</strong>
                        <p class={styles.help}>
                          {entry().config.enabled ? '已启用' : '已停用'} · 每{' '}
                          {entry().config.interval_seconds} 秒 ·{' '}
                          {entry().config.action.kind === 'prompt' ? '提示词' : '脚本'} · 下次：
                          {entry().config.enabled ? time(entry().next_at) : '已停用'}
                        </p>
                        <p class={styles.help}>
                          {entry().running_at != null
                            ? '运行中'
                            : entry().last_run
                              ? `最近：${statuses[entry().last_run!.status]} · 通知：${notifications[entry().last_run!.notification]}`
                              : '尚未运行'}
                        </p>
                      </div>
                      <div class={styles.actions}>
                        <Button class="secondary-button" disabled={busy()} onClick={() => edit(entry())}>
                          编辑
                        </Button>
                        <Button
                          class="secondary-button"
                          disabled={busy() || !canWrite()}
                          onClick={() => toggle(entry())}
                        >
                          {entry().config.enabled ? '停用' : '启用'}
                        </Button>
                        <Button
                          class="secondary-button"
                          disabled={busy()}
                          onClick={() => {
                            setHistory(entry());
                            setEditing(undefined);
                            setDeleting(undefined);
                          }}
                        >
                          历史
                        </Button>
                        <Button
                          class="secondary-button danger-text"
                          disabled={busy()}
                          onClick={() => {
                            setDeleting(entry());
                            setEditing(undefined);
                            setHistory(undefined);
                          }}
                        >
                          删除
                        </Button>
                      </div>
                    </li>
                  );
                }}
              </For>
            </ul>
          </>
        )}
      </Show>
      <Show when={deleting()}>
        {(current) => (
          <div class={styles.panel}>
            <p>删除“{current().config.name}”将同时删除运行记录；已提交的会话历史仍保留。</p>
            <div class={styles.actions}>
              <Button class="secondary-button" disabled={busy()} onClick={() => setDeleting(undefined)}>
                取消
              </Button>
              <Button
                class="secondary-button danger-text"
                disabled={busy() || !canWrite()}
                onClick={() => remove(current())}
              >
                确认删除
              </Button>
            </div>
          </div>
        )}
      </Show>
      <Show when={editing() !== undefined}>
        <form class={styles.panel} onSubmit={save}>
          <h3>{editing() ? '编辑任务' : '添加任务'}</h3>
          <FormField label="名称" value={name()} onChange={setName} disabled={saving()}>
            <TextField.Input required />
          </FormField>
          <FormField label="间隔（秒）" value={interval()} onChange={setInterval} disabled={saving()}>
            <TextField.Input type="number" min="1" step="1" required />
          </FormField>
          <CheckField label="启用" checked={enabled()} onChange={setEnabled} disabled={saving()}>
            启用
          </CheckField>
          <SelectField
            label="任务类型"
            fieldLabel="任务类型"
            value={kind()}
            options={[
              { value: 'prompt', label: '提示词' },
              { value: 'script', label: '脚本' },
            ]}
            disabled={saving()}
            onChange={(value) => {
              setKind(value as 'prompt' | 'script');
              setConfirmed(false);
            }}
          />
          <FormField
            label={kind() === 'prompt' ? '提示词' : '脚本'}
            value={text()}
            onChange={setText}
            disabled={saving()}
          >
            <TextField.TextArea required rows={5} />
          </FormField>
          <Show when={kind() === 'script'}>
            <p class={styles.help}>脚本使用 Bash，以宿主账户权限执行，可能产生不可撤销的副作用。</p>
            <FormField
              label="超时（秒，留空为不设超时）"
              value={timeout()}
              onChange={setTimeoutValue}
              disabled={saving()}
            >
              <TextField.Input type="number" min="1" step="1" />
            </FormField>
            <SelectField
              label="通知"
              fieldLabel="通知"
              value={notify()}
              options={[
                { value: 'none', label: '不通知' },
                { value: 'inject', label: '注入（不唤醒）' },
                { value: 'followup', label: '后续消息（请求推进）' },
              ]}
              disabled={saving()}
              onChange={(value) => setNotify(value as typeof notify extends () => infer T ? T : never)}
            />
            <p class={styles.help}>仅成功且 stdout 非空白时通知；入队不代表 AI 已处理。</p>
            <CheckField
              label="确认脚本执行风险"
              checked={confirmed()}
              onChange={setConfirmed}
              disabled={saving()}
            >
              我确认以宿主权限执行此脚本及其通知设置
            </CheckField>
          </Show>
          <div class={styles.actions}>
            <Button
              class="secondary-button"
              type="button"
              disabled={saving()}
              onClick={() => setEditing(undefined)}
            >
              取消
            </Button>
            <Button class="primary-button" type="submit" disabled={busy() || !canWrite()}>
              保存
            </Button>
          </div>
        </form>
      </Show>
      <Show when={history()} keyed>
        {(schedule) => <History botId={props.botId} schedule={schedule} observe={props.observe} />}
      </Show>
      <Show when={error()}>
        <p class="form-error" role="alert">
          {error()}{' '}
          <Show when={!schedules()}>
            <Button class="text-button" disabled={busy()} onClick={() => void load()}>
              重试读取
            </Button>
          </Show>
          <Show when={schedules()}>
            版本冲突时请重新读取后再操作。{' '}
            <Button class="text-button" disabled={busy()} onClick={() => void load()}>
              重新读取
            </Button>
          </Show>
        </p>
      </Show>
    </section>
  );
}
