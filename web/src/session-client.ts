import { createSignal } from 'solid-js';
import { RpcClient, RpcError } from './rpc-client';
import { createSessionState, type TranscriptRow } from './session-state';
import type {
  CopyTarget,
  MessageDetail,
  ReasoningDetail,
  SummaryDetail,
  SessionBatch,
  SessionClosed,
  SessionHistory,
  SessionScope,
  SessionSnapshot,
  ToolDetail,
} from './session-wire';

type ItemDetail = MessageDetail | ReasoningDetail | ToolDetail | SummaryDetail;
type Watch = ReturnType<ReturnType<typeof createSessionState>['installSnapshot']>;
type Connection = {
  identity: number;
  details: Map<TranscriptRow, Promise<ItemDetail>>;
  watch?: { id: string; reader: Watch };
  opening?: Promise<void>;
  older?: Promise<void>;
  closed?: RpcError;
};

/** RPC binding for one exact session/branch. Call open after each
 * initialized connection. The socket owner decides when to reconnect; this
 * binding never retries a write or opens a second server watch on that socket. */
export function bindSession(rpc: RpcClient, target: SessionScope, options: { history?: boolean } = {}) {
  const scope = { ...target };
  const session = createSessionState(scope);
  const [opened, setOpened] = createSignal<number>();
  const [fault, setFault] = createSignal<RpcError>();
  const [retired, retire] = createSignal(false);
  let connection: Connection | undefined;
  let instance: string | undefined;
  const current = (lease: Connection) => connection === lease && rpc.identity() === lease.identity;
  const visible = () =>
    !retired() && (rpc.identity() === undefined || !instance || instance === rpc.instanceId);
  function closeWatch(identity: number, watch_id: string) {
    if (rpc.identity() !== identity) return;
    // A failed close is only actionable while this socket still owns the watch.
    void rpc.call<null>('watch/close', { watch_id }).catch(() => {
      if (rpc.identity() === identity) rpc.disconnectForRecovery();
    });
  }
  function close(lease: Connection, error: RpcError) {
    lease.closed = error;
    setOpened(undefined);
    if (error.kind === 'NotFound' || error.kind === 'Forbidden') retire(true);
    setFault(error);
  }

  const unlisten = rpc.listenNotifications((method, params) => {
    const lease = connection;
    if (!lease?.watch || lease.closed || !current(lease)) return;
    if (method === 'watch.events') {
      if (lease.watch.reader.apply(params as SessionBatch) === 'reopen')
        close(lease, new RpcError('会话事件不连续，请重新连接', 'Conflict'));
    } else if (method === 'watch.closed') {
      const frame = params as SessionClosed;
      if (frame.watch_id === lease.watch.id)
        close(lease, new RpcError('会话观察已关闭：' + frame.reason, frame.reason));
    }
  });

  async function synchronize(lease: Connection) {
    if (!lease.watch) {
      await rpc.call<SessionSnapshot>('watch/open', { kind: 'session', ...scope }, (snapshot) => {
        // Install before RpcClient dispatches the next ordered notification,
        // even if it is inside the same JSON-RPC envelope as the open reply.
        if (current(lease)) {
          lease.watch = { id: snapshot.watch_id, reader: session.installSnapshot(snapshot) };
          setOpened(lease.identity);
        } else closeWatch(lease.identity, snapshot.watch_id);
      });
    }
    while (options.history !== false && current(lease) && !lease.closed && lease.watch) {
      const reader = lease.watch.reader;
      const request = reader.historyRequest();
      if (!request) return;
      const page = await rpc.call<SessionHistory>('session/history', request);
      if (current(lease) && !lease.closed) reader.installHistory(request, page);
    }
    if (lease.closed) throw lease.closed;
  }

  function loadOlder(place: (apply: () => void) => void) {
    const lease = connection;
    const reader = lease?.watch?.reader;
    const request = reader?.olderRequest();
    if (!lease || !reader || !request || lease.closed || !current(lease)) return;
    return (lease.older ??= rpc
      .call<SessionHistory>('session/history', request)
      .then((page) => {
        if (current(lease) && !lease.closed)
          place(() => {
            reader.installHistory(request, page);
          });
      })
      .catch((error: unknown) => {
        if (current(lease) && !lease.closed) throw error;
      })
      .finally(() => {
        lease.older = undefined;
      }));
  }

  async function open() {
    if (retired()) throw new RpcError('会话观察已失效', 'Conflict');
    const identity = rpc.identity();
    if (identity === undefined) throw new RpcError('连接尚未就绪');
    if (instance !== undefined && instance !== rpc.instanceId) {
      retire(true);
      throw new RpcError('服务实例已更换，请重新打开会话', 'Conflict');
    }
    instance = rpc.instanceId;
    if (connection?.identity !== identity) {
      connection = { identity, details: new Map() };
      setFault(undefined);
    }
    const lease = connection;
    if (lease.closed) throw lease.closed;
    return (lease.opening ??= synchronize(lease).finally(() => {
      lease.opening = undefined;
    }));
  }

  const detailEpoch = () => {
    const identity = opened();
    return visible() && rpc.identity() === identity ? identity : undefined;
  };
  async function readDetail<K extends ItemDetail['kind']>(
    kind: K,
    row: TranscriptRow,
    epoch: number,
    terminal: boolean,
  ) {
    const matches = () => {
      const value = row.value();
      return (
        detailEpoch() === epoch &&
        value.kind !== 'recovering' &&
        value.item.kind === kind &&
        (value.kind === 'committed') === terminal
      );
    };
    if (!matches()) return;
    // A live detail can change between reads. Only committed rows share a
    // pending request, and only within the same connection.
    const pending = terminal ? connection!.details : undefined;
    let request = pending?.get(row);
    if (!request) {
      request = rpc
        .call<ItemDetail>('session/itemDetail', { ...scope, item_id: row.id })
        .finally(() => pending?.delete(row));
      pending?.set(row, request);
    }
    const detail = await request;
    if (!matches()) return;
    if (detail.kind !== kind || detail.item_id !== row.id)
      throw new RpcError('详情与当前记录不匹配', 'Conflict');
    return detail as Extract<ItemDetail, { kind: K }>;
  }
  const reasoning = {
    epoch: detailEpoch,
    read: (row: TranscriptRow, epoch: number, terminal: boolean) =>
      readDetail('reasoning', row, epoch, terminal),
  };
  const tool = {
    epoch: detailEpoch,
    read: (row: TranscriptRow, epoch: number, terminal: boolean) => readDetail('tool', row, epoch, terminal),
  };

  const summary = {
    epoch: detailEpoch,
    read: (row: TranscriptRow, epoch: number, terminal: boolean) =>
      readDetail('summary', row, epoch, terminal),
  };

  const input = {
    epoch: detailEpoch,
    read: async (row: TranscriptRow, epoch: number, terminal: boolean) => {
      const detail = await readDetail('message', row, epoch, terminal);
      if (!detail) return;
      const item = row.value().item;
      if (item.kind !== 'message' || item.submission === null)
        throw new RpcError('详情与当前记录不匹配', 'Conflict');
      const texts = new Map(detail.texts.map(({ index, text }) => [index, text]));
      let count = 0;
      const content = item.content.map((slot, index) => {
        if (slot.kind !== 'text' || !slot.truncated) return slot;
        ++count;
        const text = texts.get(index);
        if (!text || text.length <= slot.text.length || !text.startsWith(slot.text))
          throw new RpcError('详情与当前记录不匹配', 'Conflict');
        return { ...slot, text, truncated: false };
      });
      if (count !== texts.size || count !== detail.texts.length)
        throw new RpcError('详情与当前记录不匹配', 'Conflict');
      return content;
    },
  };

  const message = {
    epoch: detailEpoch,
    read: async (row: TranscriptRow, epoch: number, terminal: boolean) => {
      const detail = await readDetail('message', row, epoch, terminal);
      if (!detail) return;
      if (detail.texts.length !== 1 || detail.texts[0].index !== 0)
        throw new RpcError('详情与当前记录不匹配', 'Conflict');
      return detail.texts[0].text;
    },
  };

  async function copyAssistant(row: TranscriptRow, atClosedHead: boolean, loadedText?: string) {
    const epoch = detailEpoch();
    const checkConnection = () => {
      if (epoch === undefined || detailEpoch() !== epoch)
        throw new RpcError('会话连接已更换，请重试复制', 'Conflict');
      return epoch;
    };
    const currentEpoch = checkConnection();
    const target = atClosedHead
      ? { item_id: row.id, index: 0 }
      : await rpc.call<CopyTarget | null>('session/copyTarget', {
          ...scope,
          anchor_item_id: row.id,
        });
    checkConnection();
    if (!target) throw new RpcError('没有可复制的正文');
    const targetRow =
      target.item_id === row.id ? row : session.rows().find((item) => item.id === target.item_id);
    const value = targetRow?.value();
    if (
      !targetRow ||
      value?.kind !== 'committed' ||
      value.item.kind !== 'message' ||
      value.item.submission !== null ||
      value.item.incomplete ||
      target.index !== 0
    )
      throw new RpcError('可复制的正文不在当前记录中', 'Conflict');
    const slot = value.item.content[target.index];
    let text = slot.text;
    if (slot.truncated) {
      const full =
        (targetRow === row ? loadedText : undefined) ?? (await message.read(targetRow, currentEpoch, true));
      checkConnection();
      if (full === undefined) throw new RpcError('复制目标不可用', 'Conflict');
      text = full;
    }
    if (!text.trim()) throw new RpcError('没有可复制的正文');
    return text;
  }

  const ready = () => detailEpoch() !== undefined;

  return {
    rows: () => (visible() ? session.rows() : []),
    state: () => (visible() ? session.state() : undefined),
    fault,
    open,
    ready,
    canLoadOlder: () => ready() && !!session.older(),
    loadOlder,
    message,
    input,
    reasoning,
    tool,
    summary,
    coverage: session.coverage,
    copyAssistant,
    dispose() {
      unlisten();
      const lease = connection;
      connection = undefined;
      if (lease?.watch) closeWatch(lease.identity, lease.watch.id);
      retire(true);
    },
  };
}
