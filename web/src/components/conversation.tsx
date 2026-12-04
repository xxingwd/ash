import {
  children,
  createEffect,
  createMemo,
  createSignal,
  For,
  mapArray,
  on,
  onCleanup,
  onMount,
  Show,
  untrack,
} from 'solid-js';
import { Button } from '@kobalte/core/button';
import { facts, conversation, itemContent, header, directoryMutationBlocked, ui } from '../store';
import { usePane } from '../session-context';
import { disclosureKey } from '../pane-state';
import { sessionIdOf, directoryOf, projectOf, sessionOf, branchReady, viewOf } from '../pane-target';
import { subscriptions } from '../subscriptions';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { createConversationScroll } from '../conversation-scroll';
import { bindTailPause, prepareDisclosure } from '../reading';
import { isAssistantText, itemCursor, reconcileTimeline, type TimelineEntry } from '../timeline';
import { turnStatsLabels } from '../turn-stats';
import type { ItemCursor, TimelineRow, TurnView } from '../protocol';
import { ScrollArea } from './scroll-area';
import { MessageList, type MessageListControls } from './message-list';
import { ItemPlacement, type ItemNodes } from './item-placement';
import { createProcessViewport } from './process-viewport';
import { createTimelineReader, createGroupReader } from '../timeline-reader';
import { ItemStep } from './step';
import { MessageStatus } from './message-status';
import { StepCopyButton } from './copy-button';
import { WithdrawInput } from './withdraw-input';
import { IconButton } from './icon-button';
import { Icon, Spinner } from './icon';
import { ReturnToBottom } from './return-to-bottom';
import { AshLogo } from './brand';
import styles from './conversation.module.css';

export function Conversation() {
  const pane = usePane();
  const ownerId = () => sessionIdOf(pane.target());
  const botMode = createMemo(() => {
    header.version();
    return ui.surface.kind === 'bots';
  });
  let viewport!: HTMLDivElement;
  let tail!: HTMLDivElement;
  let list: MessageListControls | undefined;
  const ids = createMemo(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return session
      ? facts
          .content(session)
          .history()
          .map((turn) => turn.id)
      : [];
  });
  type HistoryRead =
    | { kind: 'loading'; release?: (restore: boolean) => void }
    | { kind: 'failed'; message: string; direction: 'before' | 'after' };
  const [historyRead, setHistoryRead] = createSignal<HistoryRead>();
  const loading = () => historyRead()?.kind === 'loading';
  const error = () => {
    const read = historyRead();
    return read?.kind === 'failed' ? read.message : '';
  };
  const sessionLoadError = createMemo(() => {
    const id = sessionIdOf(pane.target());
    return id ? (subscriptions.sessionFailure(id) ?? actions.history.error(id)) : undefined;
  });
  const historyTarget = createMemo(() => {
    conversation.version();
    const session = sessionOf(pane.target());
    const observed = session && subscriptions.identity(session.id);
    return observed ? `${session.id}/${session.selected_branch_id}/${observed}` : undefined;
  });
  const clearHistoryRead = () => {
    const read = historyRead();
    if (read?.kind === 'loading') read.release?.(false);
    setHistoryRead(undefined);
  };
  let frame = 0;
  const scroll = createConversationScroll({
    reading: () => pane.reading(),
    host: () => viewport,
    tail: () => tail,
    restoreAnchor: (target, offset) => list?.restore(target, offset) ?? false,
    onScrollAway: () => scheduleHistory(),
  });
  const loadHistory = async (direction: 'before' | 'after') => {
    const target = historyTarget();
    const session = sessionOf(pane.target());
    const cursor = session && facts.content(session.id)[direction]();
    if (!target || !session || !cursor || loading()) return;
    const anchor = [...viewport.querySelectorAll<HTMLElement>('.conversation-slot')].find(
      (node) => node.getBoundingClientRect().bottom > viewport.getBoundingClientRect().top,
    );
    const read: HistoryRead = { kind: 'loading', release: list?.hold(anchor) };
    setHistoryRead(read);
    // Adding the loading row must not move the reader; hold again after it is in flow
    // so the eventual page merge is anchored to the position actually being read.
    read.release?.(true);
    read.release = list?.hold(anchor);
    let failure: string | undefined;
    try {
      await actions.history.loadPage(session.id, session.selected_branch_id, {
        kind: direction,
        turn_id: cursor,
      });
      if (historyRead() === read && historyTarget() === target) conversation.publish();
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
    } finally {
      if (historyRead() === read)
        requestAnimationFrame(() => {
          if (historyRead() !== read) return;
          const current = historyTarget() === target;
          setHistoryRead(current && failure ? { kind: 'failed', message: failure, direction } : undefined);
          read.release?.(current);
          scheduleHistory();
        });
    }
  };
  function scheduleHistory() {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const session = sessionIdOf(pane.target());
      if (
        !session ||
        !viewport?.clientHeight ||
        loading() ||
        error() ||
        scroll.dragging() ||
        window.getSelection()?.toString() ||
        (!facts.content(session).before() && !facts.content(session).after()) ||
        !historyTarget()
      )
        return;
      const reading = pane.reading();
      if (
        facts.content(session).before() &&
        ((reading.following && viewport.scrollHeight <= viewport.clientHeight + 1) ||
          (!reading.following && viewport.scrollTop <= Math.min(480, viewport.clientHeight / 2)))
      )
        void loadHistory('before');
      else if (
        facts.content(session).after() &&
        viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight <=
          Math.min(480, viewport.clientHeight / 2)
      )
        void loadHistory('after');
    });
  }
  createEffect(() => {
    conversation.version();
    scheduleHistory();
    scroll.schedule();
  });
  createEffect(
    on(historyTarget, () => {
      clearHistoryRead();
      scheduleHistory();
    }),
  );
  onMount(() => onCleanup(bindTailPause(viewport, scroll.beforeDisclosure)));
  document.addEventListener('selectionchange', scheduleHistory);
  onCleanup(() => {
    document.removeEventListener('selectionchange', scheduleHistory);
    cancelAnimationFrame(frame);
    clearHistoryRead();
  });
  const origin = () => {
    const view = viewOf(pane.target());
    return view ? { paneId: pane.paneId, view } : null;
  };
  return (
    <div class="transcript-frame">
      <ScrollArea
        id={pane.domId('conversation')}
        ref={(node) => {
          viewport = node;
          pane.refs.host = node;
        }}
        class={`conversation ${styles.viewport}`}
        tabIndex={0}
        aria-label="会话历史"
        data-pane={pane.paneId}
        data-session={sessionIdOf(pane.target()) ?? ''}
        onSizeChange={() => {
          scroll.onSizeChange();
          scheduleHistory();
        }}
        onScroll={scroll.onScroll}
        onScrollDragChange={(dragging) => {
          scroll.onDragChange(dragging);
          if (!dragging) scheduleHistory();
        }}
        onTouchMove={scroll.pause}
        onKeyDown={(event) => {
          if (event.target !== viewport) return;
          if (['ArrowUp', 'PageUp', 'Home'].includes(event.key)) scroll.pause();
          if (['ArrowDown', 'PageDown', 'End'].includes(event.key)) scroll.interrupt();
        }}
        onWheel={(event) => {
          if (event.ctrlKey || event.shiftKey) return;
          if (event.deltaY < 0) {
            scroll.pause();
            scheduleHistory();
          } else if (event.deltaY > 0) scroll.interrupt();
        }}
      >
        <Show when={ownerId() && viewOf(pane.target())?.pendingCopy && !directoryMutationBlocked(ownerId()!)}>
          <Button
            class="secondary-button"
            onClick={() => {
              const value = origin();
              if (value) void actions.confirmCopy(value);
            }}
          >
            确认上次复制结果
          </Button>
        </Show>
        <Show
          when={
            viewOf(pane.target())?.pendingBranch &&
            branchReady(viewOf(pane.target()), sessionOf(pane.target()))
          }
        >
          <Button
            class="secondary-button"
            onClick={() => {
              const value = origin();
              if (value) void actions.confirmBranch(value);
            }}
          >
            确认上次分支结果
          </Button>
        </Show>
        <Show when={sessionOf(pane.target())?.origin}>
          {(source) => (
            <Button
              class="secondary-button"
              onClick={() => {
                const project = projectOf(pane.target());
                if (project) actions.navigate(project, source().session_id);
              }}
            >
              打开源会话
            </Button>
          )}
        </Show>
        <Show
          when={viewOf(pane.target())}
          fallback={
            <div class="welcome">
              <AshLogo />
              <Show
                when={pane.paneId === 'primary' && botMode()}
                fallback={
                  <>
                    <h2>从一个想法开始</h2>
                    <p>打开项目，和 Ash 一起把想法变成代码。</p>
                    <div class="welcome-actions">
                      <Button class="primary-button" onClick={openProjectDialog}>
                        <Icon name="folder" />
                        打开项目
                      </Button>
                      <IconButton
                        class="icon-button"
                        onClick={() => openCommandPalette()}
                        aria-label="搜索会话与命令"
                        tooltip="搜索会话与命令"
                      >
                        <Icon name="search" />
                      </IconButton>
                    </div>
                  </>
                }
              >
                <h2>与 Bot 对话</h2>
                <p>从左侧菜单选择或新建 Bot，即可开始对话。</p>
              </Show>
            </div>
          }
        >
          <Show when={error()}>
            <div class="read-error" role="alert">
              {error()}{' '}
              <Button
                class="text-button"
                onClick={() => {
                  const read = historyRead();
                  if (read?.kind === 'failed') void loadHistory(read.direction);
                }}
              >
                重试
              </Button>
            </div>
          </Show>
          <Show when={loading()}>
            <TranscriptLoading />
          </Show>
          <Show when={sessionLoadError()}>
            {(failure) => (
              <div class="read-error" role="alert">
                会话加载失败：{failure().message}{' '}
                <Button
                  class="text-button"
                  onClick={() => {
                    const id = sessionIdOf(pane.target());
                    if (id) {
                      if (subscriptions.sessionFailure(id)) subscriptions.retrySession(id);
                      else void actions.history.invalidate(id);
                    }
                  }}
                >
                  重试
                </Button>
              </div>
            )}
          </Show>
          <Show when={!sessionLoadError() && sessionIdOf(pane.target()) && !viewOf(pane.target())?.loaded}>
            <p class="resource-empty" role="status">
              <Spinner /> 正在加载会话…
            </p>
          </Show>
          <Show when={!ids().length && viewOf(pane.target())?.loaded && !pane.readOnly()}>
            <div class="welcome draft-welcome">
              <AshLogo />
              <h2>想做点什么？</h2>
              <p>描述任务，剩下的交给 Ash。</p>
              <div class="suggestion-grid">
                <For
                  each={
                    [
                      { icon: 'code', label: '了解项目', text: '帮我了解这个项目的结构和主要功能' },
                      { icon: 'search', label: '排查问题', text: '检查这个项目，找出需要修复的问题' },
                      { icon: 'pencil', label: '改进代码', text: '审查代码并提出具体的改进建议' },
                    ] as const
                  }
                >
                  {(suggestion) => (
                    <Button
                      class="suggestion"
                      onClick={() => {
                        const view = viewOf(pane.target());
                        if (!view) return;
                        view.setComposer('message', suggestion.text);
                        actions.draftChanged(view);
                        pane.refs.input?.focus();
                      }}
                    >
                      <Icon name={suggestion.icon} />
                      {suggestion.label}
                    </Button>
                  )}
                </For>
              </div>
            </div>
          </Show>
          <Show when={pane.readOnly()}>
            <p class="resource-empty">外部会话 · 网页只读</p>
          </Show>
          <MessageList
            ids={ids()}
            ref={(value) => {
              list = value;
            }}
            render={(id) => <TurnRow id={id} latest={ids().at(-1) === id} />}
          />
        </Show>
        <div ref={tail} aria-hidden="true" />
      </ScrollArea>
      <ReturnToBottom
        onClick={() => scroll.toBottom()}
        id={pane.domId('scroll-bottom')}
        visible={!scroll.atBottom()}
      />
    </div>
  );
}

function TurnRow(props: { id: string; latest: boolean }) {
  const pane = usePane();
  const turn = createMemo(() => {
    conversation.version();
    return viewOf(pane.target())?.content?.turns.get(props.id);
  });
  const items = createMemo(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    const branch = session && facts.sessions.get(session)?.selected_branch_id;
    return session && branch ? facts.content(session).visibleItemsFor(branch, props.id) : [];
  });
  const running = () => turn()?.state.kind === 'running';
  const outerKey = () => disclosureKey(props.id, running());
  const outerOpen = () => pane.reading().disclosures[outerKey()] ?? running();
  const [protectedOuter, setProtectedOuter] = createSignal(false);
  let outerBody!: HTMLDivElement;
  onMount(() => {
    const protect = () => {
      const selection = window.getSelection();
      setProtectedOuter(
        outerBody.contains(document.activeElement) ||
          !!(
            selection?.rangeCount &&
            !selection.isCollapsed &&
            selection.getRangeAt(0).intersectsNode(outerBody)
          ),
      );
    };
    document.addEventListener('selectionchange', protect);
    outerBody.addEventListener('focusin', protect);
    outerBody.addEventListener('focusout', protect);
    onCleanup(() => {
      document.removeEventListener('selectionchange', protect);
      outerBody.removeEventListener('focusin', protect);
      outerBody.removeEventListener('focusout', protect);
    });
  });
  const observed = () => sessionIdOf(pane.target());
  const reader = createTimelineReader({
    target: () => {
      const session = observed();
      const value = turn();
      return session && value ? { observed: session, session: value.session_id, turn: value.id } : undefined;
    },
    open: outerOpen,
    running,
  });
  const { pages, rows: directory, load, loading, error: pageError, retry } = reader;
  const members = createMemo(() => items().map(({ id, position }) => ({ id, position })), [], {
    equals: (a, b) =>
      a.length === b.length &&
      a.every((item, index) => item.id === b[index].id && item.position === b[index].position),
  });
  const initialInput = () => {
    const first = items()[0];
    return first?.position === 0 && first.body.kind === 'message' && first.body.source.kind !== 'assistant'
      ? first.id
      : undefined;
  };
  const isUserInput = (id: string) => {
    const body = items().find((item) => item.id === id)?.body;
    return id === initialInput() && body?.kind === 'message' && body.source.kind === 'user';
  };
  const canRegenerate = () => {
    const input = initialInput();
    return !pane.readOnly() && props.latest && !!input && isUserInput(input) && !!turn()?.has_output;
  };
  const regenerateDisabled = () => {
    header.version();
    const view = viewOf(pane.target());
    return !!view?.pendingBranch || !branchReady(view, sessionOf(pane.target()));
  };
  const finalItem = createMemo(() => {
    if (running()) return undefined;
    const visible = items();
    if (pages().at(-1)?.range.after === null) {
      const last = directory().at(-1);
      const item =
        last?.kind === 'item' ? visible.find((item) => item.id === last.cursor.item_id) : undefined;
      return item && isAssistantText(item) ? item.id : undefined;
    }
    const session = observed();
    const histories = session
      ? [...facts.content(session).ranges.values()].filter(({ range }) => range.turn_ids.includes(props.id))
      : [];
    const item = visible.findLast(({ id }) => histories.some(({ ids }) => ids.has(id)));
    return item && isAssistantText(item) ? item.id : undefined;
  });
  const copyBranch = createMemo(() => {
    conversation.version();
    const session = observed();
    return session ? facts.sessions.get(session)?.selected_branch_id : undefined;
  });
  const copyItem = createMemo(() => {
    conversation.version();
    const session = observed();
    return session ? facts.content(session).copyItemFor(props.id) : undefined;
  });
  const copyReply = createMemo(() => {
    const session = observed();
    const branch = copyBranch();
    const item = copyItem();
    if (!session || !branch || !item) return undefined;
    return () => readReplyText(session, branch, props.id, item);
  });
  const [retireVersion, setRetireVersion] = createSignal(0);
  let retireFrame = 0;
  let retiring = false;
  onCleanup(() => cancelAnimationFrame(retireFrame));
  const groups = createMemo<{
    current: DisplayRow[];
    display: DisplayRow[];
    outside?: string;
    staging: boolean;
  }>(
    (previous) => {
      retireVersion();
      const rows = directory().filter((row) => row.kind !== 'item' || row.cursor.item_id !== initialInput());
      const outside = finalItem();
      const final = outside && items().find((item) => item.id === outside);
      if (final && !rows.some((row) => row.kind === 'item' && row.cursor.item_id === outside))
        rows.push({ kind: 'item', cursor: itemCursor(final) });
      const preferred = new Set(
        previous.current
          .filter(
            (row) =>
              row.kind === 'group' &&
              untrack(() => pane.reading().disclosures[disclosureKey(row.id, running())]) === true,
          )
          .map((row) => row.id),
      );
      const current = reconcileTimeline(rows, previous.current, preferred).map((row): DisplayRow =>
        row.kind === 'item'
          ? row
          : {
              ...row,
              ids: members()
                .filter((item) => row.start.position <= item.position && item.position <= row.end.position)
                .map((item) => item.id),
            },
      );
      const byId = new Map(current.map((row) => [row.id, row]));
      const changed =
        previous.current.some((old) => {
          const next = byId.get(old.id);
          return (
            !next ||
            (old.kind === 'group' &&
              next.kind === 'group' &&
              (old.ids.length !== next.ids.length || old.ids.some((id, index) => id !== next.ids[index])))
          );
        }) || outside !== previous.outside;
      const staging = !retiring && (previous.staging || changed);
      const display = staging
        ? [
            ...previous.display.map((row) => byId.get(row.id) ?? row),
            ...current.filter((row) => !previous.display.some((old) => old.id === row.id)),
          ]
        : current;
      retiring = false;
      if (staging && !retireFrame)
        retireFrame = requestAnimationFrame(() => {
          retireFrame = 0;
          retiring = true;
          setRetireVersion((version) => version + 1);
        });
      return { current, display, outside, staging };
    },
    { current: [], display: [], staging: false },
  );
  const directIds = createMemo(() =>
    directory().flatMap((row) => (row.kind === 'item' ? [row.cursor.item_id] : [])),
  );
  const demand = facts.reader();
  const [memberDemand, setMemberDemand] = createSignal(new Map<string, readonly string[]>());
  createEffect(() => {
    const session = observed();
    if (session) demand.use(session, [props.id, ...directIds(), ...[...memberDemand().values()].flat()]);
  });
  onCleanup(demand.release);
  const demandMembers = (group: string, ids: readonly string[]) => {
    setMemberDemand((previous) => {
      const old = previous.get(group) ?? [];
      if (old.length === ids.length && old.every((id, index) => id === ids[index])) return previous;
      const next = new Map(previous);
      if (ids.length) next.set(group, ids);
      else next.delete(group);
      return next;
    });
  };
  const entries = mapArray(
    () => {
      const direct = new Set(directIds());
      if (initialInput()) direct.add(initialInput()!);
      if (finalItem()) direct.add(finalItem()!);
      for (const ids of memberDemand().values()) for (const id of ids) direct.add(id);
      return items()
        .filter((item) => direct.has(item.id))
        .map((item) => item.id);
    },
    (id) => {
      const overview = createMemo(() => {
        conversation.version();
        itemContent.version();
        return viewOf(pane.target())?.content?.items.get(id);
      });
      const content = children(() => (
        <Show when={turn() && !!observed() && overview()}>
          {(item) => (
            <ItemStep
              observed={observed()!}
              sessionId={turn()!.session_id}
              item={item()}
              running={running()}
              directory={directoryOf(pane.target())}
              expanded={pane.reading().expanded}
              actions={isUserInput(id) ? <InputActions id={id} turnId={props.id} /> : undefined}
              process={id !== initialInput()}
            />
          )}
        </Show>
      ));
      return { id, content };
    },
  );
  const nodes = () => new Map(entries().map((entry) => [entry.id, entry.content]));
  const outerBoundary = (edge: 'before' | 'after') =>
    (edge === 'before' ? pages()[0] : pages().at(-1))?.range[edge];
  const rowEntries = mapArray(
    () => groups().display.map((row) => row.id),
    (id) => {
      const row = () => groups().display.find((candidate) => candidate.id === id);
      const active = () => groups().current.some((candidate) => candidate.id === id);
      const content = children(() => (
        <Show when={row()}>
          {(current) => (
            <Show
              when={current().kind === 'group'}
              fallback={<ItemPlacement ids={[id]} nodes={nodes()} active={active()} />}
            >
              <ProcessGroup
                turn={turn()!}
                row={current() as DirectoryGroup}
                active={active() && outerOpen()}
                staging={groups().staging}
                nodes={nodes()}
                demand={(ids) => demandMembers(id, ids)}
              />
            </Show>
          )}
        </Show>
      ));
      return { id, content };
    },
  );
  const rowNodes = () => new Map(rowEntries().map((entry) => [entry.id, entry.content]));
  const hasProcess = () =>
    !pages().length ||
    !!outerBoundary('before') ||
    !!outerBoundary('after') ||
    groups().current.some((row) => row.id !== finalItem());
  return (
    <Show when={turn()}>
      {(value) => (
        <div class="conversation-entry" data-turn={props.id} aria-busy={running()}>
          <ItemBoundary
            cursor={outerOpen() ? outerBoundary('before') : null}
            loading={loading()}
            error={pageError()}
            load={(cursor) => void load({ kind: 'before', cursor })}
          />
          <Show when={initialInput()}>{(id) => <ItemPlacement ids={[id()]} nodes={nodes()} />}</Show>
          <div
            class="conversation-message assistant-message"
            classList={{ [styles.afterInput]: !!initialInput() }}
          >
            <MessageStatus
              turn={value()}
              toggle={hasProcess()}
              open={outerOpen()}
              onToggle={(node) => {
                prepareDisclosure(node, false);
                pane.reading().setDisclosure(outerKey(), !outerOpen());
              }}
            />
            <Show when={pageError()}>
              <div class="read-error" role="alert">
                {pageError()}{' '}
                <Button class="text-button" onClick={retry}>
                  重试
                </Button>
              </div>
            </Show>
            <div
              ref={outerBody}
              class={styles.directory}
              hidden={(!outerOpen() || !hasProcess()) && !protectedOuter()}
            >
              <Show when={loading() && !pages().length}>
                <TranscriptLoading />
              </Show>
              <ItemPlacement
                ids={groups()
                  .display.filter((row) => row.id !== finalItem())
                  .map((row) => row.id)}
                nodes={rowNodes()}
                staging={groups().staging}
              />
            </div>
            <ItemPlacement
              ids={finalItem() ? [finalItem()!] : []}
              nodes={rowNodes()}
              staging={groups().staging}
            />
            <Show when={!running() && turn()?.state.kind === 'finished' && (copyReply() || canRegenerate())}>
              <div class="message-actions">
                <Show when={copyReply()}>{(text) => <StepCopyButton text={text()} />}</Show>
                <Show when={canRegenerate()}>
                  <IconButton
                    variant="action"
                    aria-label="重新生成"
                    tooltip="重新生成"
                    disabled={regenerateDisabled()}
                    onClick={() => {
                      const view = viewOf(pane.target());
                      if (view && canRegenerate() && !regenerateDisabled())
                        void actions.branch('regenerate', props.id, { paneId: pane.paneId, view });
                    }}
                  >
                    <Icon name="refresh" />
                  </IconButton>
                </Show>
              </div>
            </Show>
          </div>
          <ItemBoundary
            cursor={outerOpen() ? outerBoundary('after') : null}
            loading={loading()}
            error={pageError()}
            load={(cursor) => void load({ kind: 'after', cursor })}
          />
        </div>
      )}
    </Show>
  );
}
function TranscriptLoading() {
  return (
    <div class={styles.loadingRow} role="status">
      <Spinner /> 正在加载…
    </div>
  );
}
function ItemBoundary(props: {
  cursor: ItemCursor | null | undefined;
  loading: boolean;
  error: string;
  load: (cursor: import('../protocol').ItemCursor) => void;
}) {
  let host!: HTMLDivElement;
  const [near, setNear] = createSignal(false);
  onMount(() => {
    const observer = new IntersectionObserver(
      (entries) => setNear(entries.some((entry) => entry.isIntersecting)),
      { root: host.closest('.conversation'), rootMargin: '200px' },
    );
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });
  createEffect(() => {
    const cursor = props.cursor;
    if (near() && cursor && !props.loading && !props.error) untrack(() => props.load(cursor));
  });
  return <div ref={host} class={styles.itemBoundary} />;
}
function InputActions(props: { id: string; turnId: string }) {
  const pane = usePane();
  const busy = () => {
    header.version();
    const view = viewOf(pane.target());
    return !!view?.pendingBranch || !branchReady(view, sessionOf(pane.target()));
  };
  return (
    <>
      <Show when={!pane.readOnly()}>
        <WithdrawInput id={props.id} />
        <IconButton
          variant="action"
          aria-label="从此输入分支"
          tooltip="从此输入分支"
          disabled={busy()}
          onClick={() => {
            const view = viewOf(pane.target());
            if (view)
              void actions.forkAt(
                { kind: 'through_item', turn_id: props.turnId, item_id: props.id },
                { paneId: pane.paneId, view },
              );
          }}
        >
          <Icon name="git" />
        </IconButton>
      </Show>
      <StepCopyButton
        text={() => {
          const session = sessionIdOf(pane.target());
          const turn = viewOf(pane.target())?.content?.turns.get(props.turnId);
          return session && turn
            ? copyInputText(session, turn.session_id, props.id)
            : Promise.reject(new Error('复制目标不可用'));
        }}
      />
    </>
  );
}
async function readReplyText(session: string, branch: string, turnId: string, id: string) {
  const owner = facts.content(session).turns.get(turnId)?.session_id;
  if (!owner) throw new Error('复制目标不可用');
  const lease = subscriptions.retainDetail(session, owner, id);
  try {
    const detail = await lease.load();
    if (
      facts.sessions.get(session)?.selected_branch_id !== branch ||
      facts.content(session).copyItemFor(turnId) !== id ||
      detail?.turn_id !== turnId ||
      detail.durability !== 'confirmed' ||
      detail.body.kind !== 'message' ||
      detail.body.source.kind !== 'assistant'
    )
      throw new Error('复制目标不可用');
    const text = detail.body.content.findLast((part) => part.kind === 'text');
    if (!text || text.truncated) throw new Error('复制目标不可用');
    return text.text;
  } finally {
    lease.release();
  }
}

async function copyInputText(observed: string, session: string, id: string) {
  const preview = facts.content(observed).items.get(id)?.body;
  if (!preview || preview.kind !== 'message') throw new Error('复制目标不可用');
  const lease = preview.has_detail ? subscriptions.retainDetail(observed, session, id) : undefined;
  try {
    const detail = (await lease?.load())?.body;
    const content = detail?.kind === 'message' ? detail.content : preview.content;
    const texts = content.flatMap((part) => (part.kind === 'text' ? [part.text] : []));
    if (lease && detail?.kind !== 'message') throw new Error('复制目标不可用');
    return texts.join('\n');
  } finally {
    lease?.release();
  }
}

type DirectoryGroup = Extract<TimelineRow, { kind: 'group' }> & { id: string; ids: string[] };
type DisplayRow = Extract<TimelineEntry, { kind: 'item' }> | DirectoryGroup;
function ProcessGroup(props: {
  turn: TurnView;
  row: DirectoryGroup;
  active: boolean;
  staging: boolean;
  nodes: ItemNodes;
  demand: (ids: readonly string[]) => void;
}) {
  const labels = createMemo(() => turnStatsLabels(props.row.stats, `${props.row.item_count} 条记录`));
  const pane = usePane();
  const running = () => props.turn.state.kind === 'running';
  const key = () => disclosureKey(props.row.id, running());
  const [autoOpen, setAutoOpen] = createSignal(props.row.active);
  createEffect(() => {
    if (running() && props.row.active) setAutoOpen(true);
  });
  const open = () => pane.reading().disclosures[key()] ?? (running() && autoOpen());
  const reader = createGroupReader({
    target: () => {
      const observed = sessionIdOf(pane.target());
      return observed ? { observed, session: props.turn.session_id, turn: props.turn.id } : undefined;
    },
    group: () => ({ start: props.row.start, end: props.row.end }),
    open,
    active: () => props.active,
  });
  const { load, loading, error, before, after, retry } = reader;
  const process = createProcessViewport({
    groupId: () => props.row.id,
    ids: () => props.row.ids,
    nodes: () => props.nodes,
    active: () => props.active,
    staging: () => props.staging,
    open,
    reading: () => pane.reading(),
    loading,
    error,
    before,
    after,
    load,
    demand: (ids) => props.demand(ids),
  });
  return (
    <div class={`transcript ${styles.transcript}`} data-process-group={props.row.id}>
      <Button
        class={styles.groupTrigger}
        aria-expanded={open()}
        aria-label={open() ? '收起过程分组' : '展开过程分组'}
        onClick={(event) => {
          const next = !open();
          prepareDisclosure(event.currentTarget, false);
          pane.reading().setDisclosure(key(), next);
        }}
      >
        <span class={styles.groupLabels}>
          <span classList={{ 'text-shimmer': props.row.active }}>{labels()[0]}</span>
          <For each={labels().slice(1)}>{(label) => <span>· {label}</span>}</For>
          <Show when={props.row.failed}>
            <span class={styles.groupFailure}>· 有失败</span>
          </Show>
        </span>
        <Icon name="chevron" class={styles.groupIcon} />
      </Button>
      <div class={`process-frame ${styles.processFrame}`} hidden={!open() && !process.protected()}>
        <ScrollArea
          ref={process.viewportRef}
          class={`process-window ${styles.processWindow}`}
          tabIndex={0}
          aria-label="执行过程"
          onSizeChange={process.resize}
          onWheel={(event) => {
            if (!event.ctrlKey && !event.shiftKey && event.deltaY < 0) process.pause();
          }}
          onKeyDown={(event) => {
            if (event.target === event.currentTarget && ['ArrowUp', 'PageUp', 'Home'].includes(event.key))
              process.pause();
          }}
          onTouchMove={process.pause}
          onScrollDragChange={process.onDragChange}
          onScroll={process.onScroll}
        >
          <Show when={error()}>
            <div class="read-error" role="alert">
              {error()}{' '}
              <Button class="text-button" onClick={retry}>
                重试
              </Button>
            </div>
          </Show>
          <Show when={loading() && !props.row.ids.length}>
            <TranscriptLoading />
          </Show>
          <div ref={process.hostRef} />
        </ScrollArea>
      </div>
    </div>
  );
}
