import {
  batch,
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
import { facts, conversation, header, directoryMutationBlocked, ui } from '../store';
import { usePane } from '../session-context';
import { disclosureKey } from '../pane-state';
import { sessionIdOf, directoryOf, projectOf, sessionOf, branchReady, viewOf } from '../pane-target';
import { subscriptions } from '../subscriptions';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { createConversationScroll } from '../conversation-scroll';
import { createDelayedLoading } from '../delayed-loading';
import { bindTailPause, prepareDisclosure } from '../reading';
import { isAssistantText, itemCursor, reconcileTimeline, type TimelineEntry } from '../timeline';
import { displayToolName } from '../tool-display';
import { turnStatsLabels } from '../turn-stats';
import type { ItemCursor, TimelineRow, TurnView } from '../protocol';
import { ScrollArea } from './scroll-area';
import { MessageList, type MessageListControls } from './message-list';
import { ItemPlacement, type ItemNodes } from './item-placement';
import { createProcessViewport } from './process-viewport';
import { createTurnProcessScroll } from './turn-process-scroll';
import { createDisclosureSlide } from './disclosure-slide';
import { createTimelineReader, createGroupReader } from '../timeline-reader';
import { ItemStep } from './step';
import { ToolRow } from './tool-row';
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
  const active = () => pane.active?.() !== false;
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
    | { kind: 'loading'; direction: 'before' | 'after'; release?: (apply?: () => void) => void }
    | { kind: 'failed'; message: string; direction: 'before' | 'after' };
  const [historyRead, setHistoryRead] = createSignal<HistoryRead>();
  const loading = () => historyRead()?.kind === 'loading';
  const showHistoryLoading = createDelayedLoading(loading);
  const error = () => {
    const read = historyRead();
    return read?.kind === 'failed' ? read.message : '';
  };
  const sessionLoadError = createMemo(() => {
    const id = sessionIdOf(pane.target());
    return id ? (subscriptions.sessionFailure(id) ?? actions.history.error(id)) : undefined;
  });
  const showInitialLoading = createDelayedLoading(
    () => !sessionLoadError() && !!sessionIdOf(pane.target()) && !viewOf(pane.target())?.loaded,
  );
  const historyTarget = createMemo(() => {
    conversation.version();
    const session = sessionOf(pane.target());
    const observed = session && subscriptions.identity(session.id);
    return observed ? `${session.id}/${session.selected_branch_id}/${observed}` : undefined;
  });
  const clearHistoryRead = () => {
    const read = historyRead();
    if (read?.kind === 'loading') read.release?.();
    setHistoryRead(undefined);
  };
  let frame = 0;
  const scroll = createConversationScroll({
    reading: () => (active() ? pane.reading() : null),
    host: () => viewport,
    tail: () => tail,
    restoreAnchor: (target, offset) => list?.restore(target, offset) ?? false,
    onScrollAway: () => scheduleHistory(),
  });
  const loadHistory = async (direction: 'before' | 'after', cursor: string) => {
    const target = historyTarget();
    const session = sessionOf(pane.target());
    if (!active() || !target || !session || loading()) return;
    const read: HistoryRead = { kind: 'loading', direction, release: list?.hold() };
    setHistoryRead(read);
    let failure: string | undefined;
    try {
      await actions.history.loadPage(session.id, session.selected_branch_id, {
        kind: direction,
        turn_id: cursor,
      });
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
    }
    if (historyRead() !== read) return;
    if (historyTarget() !== target) {
      clearHistoryRead();
      return;
    }
    const apply = () =>
      batch(() => {
        setHistoryRead(failure ? { kind: 'failed', message: failure, direction } : undefined);
        if (!failure) conversation.publish();
      });
    if (read.release) read.release(apply);
    else apply();
    scheduleHistory();
  };
  function scheduleHistory() {
    if (!active() || frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      const session = sessionIdOf(pane.target());
      const height = viewport?.clientHeight;
      if (
        !active() ||
        !session ||
        !height ||
        loading() ||
        error() ||
        scroll.dragging() ||
        window.getSelection()?.toString() ||
        !historyTarget()
      )
        return;
      const top = viewport.scrollTop;
      const lastTop = viewport.scrollHeight - height;
      const threshold = Math.min(480, height / 2);
      const nearBefore = pane.reading().following ? lastTop <= 1 : top <= threshold;
      const nearAfter = lastTop - top <= threshold;
      if (!nearBefore && !nearAfter) return;
      const { before, after } = facts.content(session).historyEdges();
      if (nearBefore && before) void loadHistory('before', before);
      else if (nearAfter && after) void loadHistory('after', after);
    });
  }
  createEffect(() => {
    if (!active()) return;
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
  onMount(() => onCleanup(bindTailPause(viewport, () => scroll.beforeDisclosure())));
  createEffect(() => {
    if (!active()) return;
    document.addEventListener('selectionchange', scheduleHistory);
    onCleanup(() => {
      document.removeEventListener('selectionchange', scheduleHistory);
      cancelAnimationFrame(frame);
      frame = 0;
    });
  });
  onCleanup(() => {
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
                  const id = sessionIdOf(pane.target());
                  const cursor =
                    id && read?.kind === 'failed' && facts.content(id).historyEdges()[read.direction];
                  if (read?.kind === 'failed' && cursor) void loadHistory(read.direction, cursor);
                }}
              >
                重试
              </Button>
            </div>
          </Show>
          <Show when={showHistoryLoading() && historyRead()?.direction === 'before'}>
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
          <Show when={showInitialLoading()}>
            <p class="resource-empty" role="status">
              <Spinner /> 正在加载会话…
            </p>
          </Show>
          <Show
            when={
              !ids().length &&
              !pane.readOnly() &&
              (pane.target().kind === 'project' || viewOf(pane.target())?.loaded)
            }
          >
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
          <Show when={showHistoryLoading() && historyRead()?.direction === 'after'}>
            <TranscriptLoading />
          </Show>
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
  const [protectedOuter, setProtectedOuter] = createSignal(false);
  let outerBody!: HTMLDivElement;
  const phase = createMemo<{ running: boolean; held: boolean }>(
    (previous) => {
      const running = turn()?.state.kind === 'running';
      if (previous.running === running) return previous;
      const held =
        !running &&
        untrack(() => {
          if (pane.active?.() === false || !outerBody?.clientHeight) return false;
          if (protectedOuter() || process.readingAway()) return true;
          prepareDisclosure(outerBody, false);
          return false;
        });
      return { running, held };
    },
    { running: false, held: false },
  );
  const running = () => phase().running;
  const outerKey = () => disclosureKey(props.id, running());
  const outerOpen = createMemo(() => pane.reading().disclosures[outerKey()] ?? (running() || phase().held));
  const process = createTurnProcessScroll({
    id: props.id,
    reading: pane.reading,
    active: () => pane.active?.() !== false,
    open: outerOpen,
  });
  const outerSlide = createDisclosureSlide(
    () => outerBody,
    outerOpen,
    () => directoryReady(),
  );
  onMount(() => {
    const protect = () => {
      if (pane.active?.() === false) return;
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
    active: pane.active,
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
        return viewOf(pane.target())?.content?.readItem(id);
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
                disclosureRunning={running() || phase().held}
                viewport={process.viewport}
                anchor={process.anchor}
                onLayout={process.schedule}
                pinGroup={process.pinGroup}
                row={current() as DirectoryGroup}
                active={active() && outerOpen()}
                parentExiting={active() && outerSlide.exiting()}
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
  const showDirectoryLoading = createDelayedLoading(
    () => outerOpen() && !running() && loading() && !pages().length,
  );
  const directoryRows = createMemo(() =>
    groups()
      .display.filter((row) => row.id !== finalItem())
      .map((row) => row.id),
  );
  const directoryReady = () => directoryRows().length > 0 || showDirectoryLoading();
  const directoryVisible = () => ((outerOpen() && hasProcess()) || protectedOuter()) && directoryReady();
  return (
    <Show when={turn()}>
      {(value) => (
        <div class="conversation-entry" data-turn={props.id} aria-busy={running()}>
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
                const next = !outerOpen();
                batch(() => {
                  if (next || (directoryVisible() && !protectedOuter())) outerSlide.play(next);
                  pane.reading().setDisclosure(outerKey(), next);
                });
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
              class={styles.disclosure}
              hidden={!directoryVisible() && !outerSlide.exiting()}
              inert={outerSlide.exiting() && !directoryVisible()}
            >
              <div class={styles.disclosureTrack}>
                <ScrollArea
                  ref={process.setViewport}
                  class={`process-window ${styles.processWindow}`}
                  tabIndex={0}
                  aria-label="执行过程"
                  onSizeChange={process.schedule}
                  onScroll={process.onScroll}
                  onScrollDragChange={process.onDragChange}
                  onTouchMove={process.pause}
                  onWheel={(event) => {
                    if (!event.ctrlKey && !event.shiftKey && event.deltaY < 0) process.pause();
                  }}
                  onKeyDown={(event) => {
                    if (
                      event.target === event.currentTarget &&
                      ['ArrowUp', 'PageUp', 'Home'].includes(event.key)
                    )
                      process.pause();
                  }}
                >
                  <div class={styles.directory}>
                    <ItemBoundary
                      cursor={outerOpen() ? outerBoundary('before') : null}
                      loading={loading()}
                      error={pageError()}
                      load={(cursor) => void load({ kind: 'before', cursor })}
                    />
                    <Show when={showDirectoryLoading()}>
                      <TranscriptLoading />
                    </Show>
                    <ItemPlacement ids={directoryRows()} nodes={rowNodes()} staging={groups().staging} />
                    <ItemBoundary
                      cursor={outerOpen() ? outerBoundary('after') : null}
                      loading={loading()}
                      error={pageError()}
                      load={(cursor) => void load({ kind: 'after', cursor })}
                    />
                  </div>
                </ScrollArea>
              </div>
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
  const pane = usePane();
  let host!: HTMLDivElement;
  const [near, setNear] = createSignal(false);
  onMount(() => {
    const observer = new IntersectionObserver(
      (entries) => setNear(entries.some((entry) => entry.isIntersecting)),
      { root: host.closest('.process-window'), rootMargin: '200px' },
    );
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });
  createEffect(() => {
    const cursor = props.cursor;
    if (pane.active?.() !== false && near() && cursor && !props.loading && !props.error)
      untrack(() => props.load(cursor));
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
  disclosureRunning: boolean;
  viewport: ReturnType<typeof createTurnProcessScroll>['viewport'];
  anchor: () => string | undefined;
  onLayout: () => void;
  pinGroup: ReturnType<typeof createTurnProcessScroll>['pinGroup'];
  row: DirectoryGroup;
  active: boolean;
  parentExiting: boolean;
  staging: boolean;
  nodes: ItemNodes;
  demand: (ids: readonly string[]) => void;
}) {
  const labels = createMemo(() => turnStatsLabels(props.row.stats, `${props.row.item_count} 条记录`));
  const pane = usePane();
  const key = () => disclosureKey(props.row.id, props.disclosureRunning);
  const open = () => pane.reading().disclosures[key()] ?? false;
  const tool = () => props.row.tool_preview;
  const toolName = () => {
    const preview = tool();
    return preview ? displayToolName(preview.name) : '执行过程';
  };
  const description = () => tool()?.description.trim();
  const overview = () => labels().join(' · ');
  const reader = createGroupReader({
    target: () => {
      const observed = sessionIdOf(pane.target());
      return observed ? { observed, session: props.turn.session_id, turn: props.turn.id } : undefined;
    },
    group: () => ({ start: props.row.start, end: props.row.end }),
    open,
    active: () => pane.active?.() !== false && props.active,
  });
  const { load, loading, error, before, after, retry } = reader;
  let frame!: HTMLDivElement;
  const showGroupLoading = createDelayedLoading(
    () => props.active && open() && loading() && !props.row.ids.length,
  );
  const groupReady = () => props.row.ids.length > 0 || showGroupLoading() || !!error();
  const slide = createDisclosureSlide(() => frame, open, groupReady);
  const process = createProcessViewport({
    viewport: props.viewport,
    anchor: props.anchor,
    onLayout: props.onLayout,
    attached: pane.active,
    ids: () => props.row.ids,
    nodes: () => props.nodes,
    active: () => props.active,
    staging: () => props.staging,
    open,
    present: () => (props.active && (open() || slide.exiting())) || (props.parentExiting && open()),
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
        aria-description={
          props.row.active
            ? [toolName(), description()].filter(Boolean).join(' · ')
            : overview() + (props.row.failed ? ' · 有失败' : '')
        }
        onClick={(event) => {
          const next = !open();
          prepareDisclosure(event.currentTarget, false);
          props.pinGroup(event.currentTarget);
          batch(() => {
            if (next || (groupReady() && !process.protected())) slide.play(next);
            pane.reading().setDisclosure(key(), next);
          });
        }}
      >
        <Show
          when={props.row.active}
          fallback={
            <ToolRow>
              {overview()}
              <Show when={props.row.failed}>
                <span class={styles.groupFailure}> · 有失败</span>
              </Show>
            </ToolRow>
          }
        >
          <ToolRow active name={toolName()} description={description()} />
        </Show>
        <Icon name="chevron" class={styles.groupIcon} />
      </Button>
      <div
        ref={frame}
        class={`process-frame ${styles.processFrame} ${styles.disclosure}`}
        hidden={!(open() && groupReady()) && !slide.exiting() && !process.protected()}
        inert={!open() && slide.exiting() && !process.protected()}
      >
        <div class={styles.disclosureTrack}>
          <Show when={error()}>
            <div class="read-error" role="alert">
              {error()}{' '}
              <Button class="text-button" onClick={retry}>
                重试
              </Button>
            </div>
          </Show>
          <Show when={showGroupLoading()}>
            <TranscriptLoading />
          </Show>
          <div ref={process.hostRef} />
        </div>
      </div>
    </div>
  );
}
