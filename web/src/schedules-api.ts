import { api } from './api';

export type ScheduleTrigger =
  | { kind: 'interval'; seconds: number }
  | { kind: 'once'; at: number }
  | { kind: 'cron'; expression: string; timezone: string };
export type ScheduleAction =
  | { kind: 'prompt'; prompt: string }
  | { kind: 'code'; code: string; timeout_seconds: number };
export type ScheduleConfig = {
  name: string;
  enabled: boolean;
  trigger: ScheduleTrigger;
  action: ScheduleAction;
};
export type RunSummary = {
  scheduled_at: number;
  started_at?: number | null;
  finished_at?: number | null;
  status: 'running' | 'succeeded' | 'failed' | 'timed_out' | 'cancelled' | 'interrupted';
  notification: 'none' | 'no_eligible_output' | 'queued' | 'coalesced' | 'suppressed' | 'unknown';
  delivered?: string | null;
  branch_id?: string | null;
  exit_code?: number | null;
  signal?: number | null;
  duration_ms?: number | null;
  error?: string | null;
  stdout_truncated: boolean;
  stderr_truncated: boolean;
};
export type RunDetail = RunSummary & { stdout: string; stderr: string };
export type Schedule = {
  id: string;
  bot_id: string;
  revision: number;
  config: ScheduleConfig;
  next_at: number;
  running_at: number | null;
  last_run: RunSummary | null;
};

const path = (bot: string) => `/api/bots/${encodeURIComponent(bot)}/schedules`;
const item = (bot: string, id: string) => `${path(bot)}/${encodeURIComponent(id)}`;
export const loadSchedules = (bot: string, signal: AbortSignal) =>
  api<{ schedules: Schedule[] }>(path(bot), { signal });
export const saveSchedule = (
  bot: string,
  config: ScheduleConfig,
  current: Schedule | undefined,
  confirmed: boolean,
  signal: AbortSignal,
) =>
  api<Schedule>(current ? item(bot, current.id) : path(bot), {
    method: current ? 'PUT' : 'POST',
    signal,
    body: current ? { config, expected_revision: current.revision } : config,
    headers: confirmed ? { 'X-Ash-Confirm-Script': 'true' } : {},
  });
export const deleteSchedule = (bot: string, schedule: Schedule, signal: AbortSignal) =>
  api<null>(`${item(bot, schedule.id)}?expected_revision=${schedule.revision}`, { method: 'DELETE', signal });
export const loadRuns = (bot: string, id: string, before: number | null, signal: AbortSignal) =>
  api<{ runs: RunSummary[]; next_before: number | null }>(
    `${item(bot, id)}/runs${before === null ? '' : `?before=${encodeURIComponent(before)}`}`,
    { signal },
  );
export const loadRun = (bot: string, id: string, at: number, signal: AbortSignal) =>
  api<RunDetail>(`${item(bot, id)}/runs/${encodeURIComponent(at)}`, { signal });
