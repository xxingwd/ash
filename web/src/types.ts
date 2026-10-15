/** Wire types mirror ash-web and the serialized ash-core journal. */
export type Phase = 'idle' | 'running' | 'cancelling' | 'compacting' | 'closing' | 'closed';
export type ExecutionStatus = 'stopped' | 'yielded' | 'failed' | 'cancelled' | 'interrupted' | 'truncated';
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type Content = { Text: string } | { Image: { media_type: string; data: number[] } };
export type Input = { content: Content[] };
export type Sender = { name: string; session_id: string };
export type SessionInput =
  | { source: 'user'; input: Input }
  | { source: 'agent'; sender: Sender; input: Input }
  | { source: 'system'; agent: Sender; diagnostic: string; status: ExecutionStatus }
  | { source: 'child_result'; agent: string; result: { text: string } };
export type ToolOutput = string | { text: string; messages?: SessionInput[] };
export type ToolResult = { Ok: ToolOutput } | { Err: string };
export type ToolCall = {
  id: string;
  name: string;
  arguments: Record<string, Json>;
  result: ToolResult | null;
};
export type Item =
  | { Text: string }
  | { Thought: { text: string; elapsed_seconds: number } }
  | { ToolCall: ToolCall }
  | { Continuation: Json };
export type Step = { items: Item[] };
export type TurnStats = { input_tokens: number; output_tokens: number; generation_ms: number };
export type TurnResult =
  | { Failed: string }
  | { Stopped: 'EndTurn' | 'MaxTokens' | { Other: string } }
  | 'Yielded'
  | 'Cancelled'
  | 'Interrupted'
  | 'Truncated';
export type Turn = { id: string; input: SessionInput; steps: Step[]; stats?: TurnStats; result: TurnResult };
export type ActiveTurn = Omit<Turn, 'result'> & {
  result?: never;
  text: string;
  thought: string;
  tools: ToolCall[];
  preview: 'thought' | 'text' | 'tool' | null;
};
export type Transcript = { turns: Turn[]; active: ActiveTurn | null; summary: string | null };
export type Agent = {
  id: string;
  name: string;
  profile: string;
  phase: Phase | null;
  queued_turns: number | null;
  last_result: ExecutionStatus | null;
  current_input: { id: string; input: SessionInput } | null;
};
export type SessionView = {
  id: string;
  title: string | null;
  phase: Phase;
  queued_turns: number;
  last_turn?: string | null;
  last_result: ExecutionStatus | null;
  current_input: Agent['current_input'];
  stats: { turns: number; completed_tool_calls: number; usage: TurnStats };
  context: { tokens: number; limit: number } | null;
  activity: { stats: TurnStats } | null;
  collaboration: { agents: Agent[]; lifecycle: string } | null;
};
export type ProjectEntry = { directory: string; name?: string | null };
export type Project = ProjectEntry & {
  sessions: { session_id: string; title: string }[];
  active_sessions: SessionView[];
  error?: string;
};
export type Baseline = {
  view: SessionView;
  turns: Turn[];
  summary: string | null;
  active: { input: { id: string; input: SessionInput }; steps: Step[] } | null;
};
export type SessionEvent =
  | { kind: 'started'; turn_id: string; input: SessionInput }
  | { kind: 'text' | 'thought'; turn_id: string; text: string }
  | { kind: 'retrying'; turn_id: string }
  | { kind: 'tool_started'; turn_id: string; id: string; name: string; arguments: Record<string, Json> }
  | { kind: 'tool_finished'; turn_id: string; id: string; result: ToolResult }
  | { kind: 'step_committed'; turn_id: string; index: number; step: Step }
  | { kind: 'finished'; turn: Turn; summary: string | null }
  | { kind: 'discarded'; turn_id: string; error: string | null }
  | { kind: 'activity' | 'context'; turn_id: string };
export type Pending = {
  id: string;
  input: SessionInput;
  status: 'sending' | 'accepted' | 'uncertain';
  observed: boolean;
  existingTurns: Set<string | undefined>;
};
export type MessageFact = { id: string; message: SessionInput; status: string; tool?: string };

export type ModelOption = { id: string; name: string; provider: string; recent: boolean };
export type Models = { current: string; choices: ModelOption[]; warning: string | null };
