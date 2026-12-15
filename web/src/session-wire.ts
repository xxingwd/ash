import type {
  Json,
  InputMode,
  MessageContentView,
  Project,
  StepPreview,
  Submission,
  ToolResource,
  Usage,
} from './protocol';

// Session snapshots and events from crates/ash-web/src/session_transport.rs.
export type SessionScope = { session_id: string; branch_id: string };
type Text = Extract<MessageContentView, { kind: 'text' }>;
type Fields = { id: string; reply_to: null };
export type AgentSource = {
  kind: 'agent';
  source:
    | { kind: 'item'; target: { session_id: string; item_id: string; content_index?: number } }
    | { kind: 'invocation'; target: { session_id: string; execution_id: string; tool_item_id: string } };
};
export type AgentFinishedSource = {
  kind: 'agent_finished';
  session_id: string;
  execution_id: string;
  result:
    | { kind: 'stopped'; reason: 'end_turn' | 'max_tokens' }
    | { kind: 'cancelled' }
    | { kind: 'interrupted' }
    | { kind: 'failed'; text: string; truncated: false };
};
type InputMessage = {
  source:
    | { kind: 'user' }
    | { kind: 'scheduled_task'; schedule_id: string; scheduled_at: string }
    | AgentSource
    | AgentFinishedSource;
  submission: Submission;
  content: readonly MessageContentView[];
};
type Assistant = { source: { kind: 'assistant' }; submission: null; content: readonly [Text] };
type ItemKey = { id: string; position: string; break_before?: true };
type Message = ItemKey & Fields & { kind: 'message' };
export type SessionMessage = Message & (InputMessage | (Assistant & { incomplete?: true }));
export type CopyTarget = { item_id: string; index: number };
export type MessageDetail = {
  kind: 'message';
  item_id: string;
  texts: readonly { index: number; text: string }[];
};
export type LiveMessage = Message & Assistant & { open_text: readonly [] | readonly [0] };
type Context = ItemKey & { kind: 'context'; text: string };
type SessionError = ItemKey & { kind: 'error'; code: string; message: string };
type Reasoning<Phase> = ItemKey & {
  kind: 'reasoning';
  phase: Phase;
  preview: string;
  elapsed_seconds: number;
};
export type LiveReasoning = Reasoning<'running'>;
export type SessionReasoning = LiveReasoning | Reasoning<'finished' | 'incomplete'>;
export type ReasoningDetail = {
  item_id: string;
  kind: 'reasoning';
  text: string;
  elapsed_seconds: number;
};
type ActiveToolPhase = 'preparing' | 'running';
type EndPhase = 'finished' | 'failed' | 'cancelled';
type Tool<Phase> = ItemKey & {
  kind: 'tool';
  call_id: string;
  name: string;
  phase: Phase;
  preview: string;
  resource: Extract<ToolResource, { kind: 'file' | 'edit' | 'url' }> | null;
  waiting_for_agent: false;
};
export type SessionTool = Tool<ActiveToolPhase | EndPhase>;
export type ToolDetail = {
  kind: 'tool';
  item_id: string;
  input?: Json;
  result?: { kind: 'output'; text: string } | { kind: 'error'; message: string } | { kind: 'unknown' };
};
type SummaryItem<Phase> = ItemKey & { kind: 'summary'; phase: Phase; preview: string };
export type SessionSummaryItem = SummaryItem<'running' | EndPhase>;
export type SummaryDetail = {
  kind: 'summary';
  item_id: string;
  result: { text: string; covered: SessionScope & { through: string } } | { error: string } | null;
};
export type LiveItem = LiveMessage | LiveReasoning | Tool<ActiveToolPhase> | SummaryItem<'running'>;
export type SessionItem =
  | SessionMessage
  | Context
  | SessionError
  | Reasoning<'finished' | 'incomplete'>
  | Tool<EndPhase>
  | SummaryItem<EndPhase>;
export type QueueEntry = Fields & InputMessage & { mode: InputMode };
export type SessionQueue = {
  paused: boolean;
  total: number;
  version: string;
  next: string | null;
  entries: readonly QueueEntry[];
};
type Result =
  | { kind: 'stopped'; reason: { kind: 'end_turn' | 'max_tokens' } }
  | { kind: 'cancelled' }
  | { kind: 'failed'; text: string; truncated: boolean };
export type SessionSummary = {
  id: string;
  project_id: string;
  parent_id: string | null;
  root_id: string;
  selected_branch_id: string;
  name: string;
  title: string | null;
  model: string;
  archived: boolean;
  created_at: string;
  updated_at: string;
  usage: Usage;
  queued: number;
  child_count: number;
  current_step: StepPreview | null;
  status: 'idle' | 'running' | 'stopping';
  active_started_at: string | null;
  last_result: Result | null;
};
export type SessionProjection = { session: SessionSummary; revision: string };
type ExecutionProjection = {
  execution_id: string | null;
  held_input_ids: string[];
  retry: { attempt: number; max_attempts: number; error: { code: string; message: string } } | null;
};
export type TaskSummary = {
  id: string;
  title: string;
  phase: 'queued' | 'running' | 'finished' | 'failed' | 'cancelled' | 'interrupted';
};
export type SessionState = SessionProjection &
  ExecutionProjection & {
    members: readonly SessionSummary[];
    tasks: readonly TaskSummary[];
    history_head: string | null;
    tail_closed: boolean;
    tail_elapsed_ms?: number;
    queue: SessionQueue;
  };
export type WatchHead = { watch_id: string; seq: string };
export type SessionSnapshot = WatchHead & { live_items: readonly LiveItem[]; state: SessionState };
type Event =
  | { type: 'message.started' | 'message.updated'; item: LiveMessage }
  | { type: 'message.delta'; item_id: string; index: 0; from_bytes: number; delta: string }
  | { type: 'message.added' | 'message.ended'; item: SessionMessage }
  | { type: 'reasoning.started'; item: LiveReasoning }
  | { type: 'reasoning.progress'; item_id: string; preview: string; elapsed_seconds: number }
  | { type: 'reasoning.ended'; item: Reasoning<'finished' | 'incomplete'> }
  | { type: 'tool.started'; item: Tool<ActiveToolPhase> }
  | ({ type: 'tool.progress'; item_id: string } & Pick<
      Tool<ActiveToolPhase>,
      'phase' | 'preview' | 'resource' | 'waiting_for_agent'
    >)
  | { type: 'tool.ended'; item: Tool<EndPhase> }
  | { type: 'summary.started'; item: SummaryItem<'running'> }
  | { type: 'summary.ended'; item: SummaryItem<EndPhase> }
  | { type: 'context.added'; item: Context }
  | { type: 'error.added'; item: SessionError }
  | { type: 'queue.updated'; queue: SessionQueue }
  | { type: 'members.updated'; members: readonly SessionSummary[] }
  | { type: 'tasks.updated'; tasks: readonly TaskSummary[] }
  | ({ type: 'execution.updated' } & ExecutionProjection)
  | ({ type: 'session.updated' } & SessionProjection)
  | { type: 'execution.elapsed'; elapsed_ms: number }
  | { type: 'tail.updated'; closed: boolean };
export type SessionBatch = WatchHead & { events: readonly Event[] };
export type SessionHistory = {
  items: readonly SessionItem[];
  through: string | null;
  more: boolean;
  elapsed_before?: readonly (readonly [position: string, milliseconds: number])[];
};
export type SessionClosed = {
  watch_id: string;
  reason: 'Overloaded' | 'NotFound' | 'Forbidden' | 'StorageUnavailable';
};

export type QueuePage = Pick<SessionQueue, 'version' | 'next' | 'entries'>;
export type CatalogSnapshot = WatchHead & {
  projects: readonly Project[];
  sessions: readonly SessionSummary[];
  bots: readonly SessionProjection[];
};
type CatalogEvent =
  | { type: 'bots.updated' }
  | { type: 'bot_sessions.updated'; sessions: readonly SessionProjection[]; removed: readonly string[] }
  | { type: 'schedules.updated'; bot_id: string }
  | { type: 'archives.invalidated' }
  | { type: 'projects.updated'; projects: readonly Project[] }
  | { type: 'sessions.updated'; sessions: readonly SessionSummary[]; removed: readonly string[] };
export type CatalogBatch = WatchHead & { events: readonly CatalogEvent[] };

export type InputWithdrawal = { input: import('./protocol').Input; mode: InputMode };
