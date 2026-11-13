import { resultLabel } from '../message-result';
import {
  children,
  createEffect,
  createMemo,
  createSignal,
  mapArray,
  onCleanup,
  onMount,
  untrack,
  For,
  Show,
} from 'solid-js';
import { render } from 'solid-js/web';
import { Button } from '@kobalte/core/button';
import { IconButton } from './icon-button';
import { StepCopyButton } from './copy-button';
import { WithdrawInput } from './withdraw-input';
import { MessageStatus } from './message-status';
import { ReturnToBottom } from './return-to-bottom';
import { conversation, facts, header, interactionLocked } from '../store';
import { usePane, type PaneBinding } from '../session-context';
import { historyPageSize, type MessageReading, type ProcessReading } from '../pane-state';
import { directoryOf, projectOf, sessionIdOf, sessionOf, targetReady, viewOf } from '../pane-target';
import { inputText, inputOf, messageText } from '../state';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { readGroups } from '../tool-display';
import type { Message, ProcessPosition } from '../protocol';
import { formatDuration } from '../format';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { MessageList, type MessageListControls } from './message-list';
import { AshLogo } from './brand';
import { PartStep, Step } from './step';
import { UserMessageBody } from './input-detail';
import {
  canRegenerateInputOrigin,
  hasProcessContent,
  partitionParts,
  partIsActive,
  visiblePart,
} from '../message-parts';
import { processGaps } from '../process-ranges';
import {
  assignScroll,
  bindTailPause,
  placedScroll,
  preserveSelection,
  pauseExpansion,
  revealExpansion,
} from '../reading';
import { createClock } from '../clock';
import { createConversationScroll } from '../conversation-scroll';
import { createTranscriptMotion } from '../transcript-motion';
import styles from './conversation.module.css';

function originOf(pane: PaneBinding) {
  const view = viewOf(pane.target());
  return view ? { paneId: pane.paneId, view } : null;
}
import { subscriptions } from '../subscriptions';
import { errorDetails } from '../api';

export function Conversation() {
  const pane = usePane();
  const allEntries = createMemo(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return session ? facts.history(session).map((m) => m.id) : [];
  });
  const demand = facts.reader();
  onCleanup(demand.release);
  createEffect(() => {
    const session = sessionIdOf(pane.target()),
      anchor = pane.reading().historyStart;
    if (session) untrack(() => demand.use(session, anchor ? [anchor] : []));
  });
  const historyTarget = createMemo(
    () => {
      conversation.version();
      const session = sessionIdOf(pane.target());
      return {
        session,
        branch: session ? facts.sessions.get(session)?.selected_branch_id : undefined,
        observation: session ? subscriptions.identity(session) : undefined,
        reading: pane.reading(),
      };
    },
    undefined,
    {
      equals: (a, b) =>
        a.session === b.session &&
        a.branch === b.branch &&
        a.observation === b.observation &&
        a.reading === b.reading,
    },
  );
  const historyLoad = createMemo(() => ({
    ...historyTarget(),
    pending: createSignal<'idle' | 'earlier' | 'gap'>('idle'),
    error: createSignal(''),
  }));
  const expanding = () => historyLoad().pending[0]() === 'earlier';
  const gapLoading = () => historyLoad().pending[0]() === 'gap';
  const historyError = () => historyLoad().error[0]();
  createEffect(() => {
    const load = historyLoad();
    const { session, branch, observation, reading } = load;
    const anchor = untrack(() => reading.historyStart);
    if (session && branch && observation && anchor && !untrack(() => reading.following))
      void subscriptions
        .history(session, branch, { kind: 'anchor', message_id: anchor })
        .then(() => {
          if (historyLoad() === load) conversation.publish();
        })
        .catch((error) => load.error[1](errorDetails(error).message));
  });
  const latestAssistantId = createMemo(() =>
    allEntries().findLast((id) => facts.messages.get(id)?.role === 'assistant'),
  );
  let viewport!: HTMLDivElement;
  let messageList: MessageListControls | undefined;
  const scroll = createConversationScroll({
    reading: () => (viewOf(pane.target()) ? pane.reading() : null),
    host: () => viewport,
    mountMessage: (id) => messageList?.mount(id)?.querySelector<HTMLElement>('.conversation-step') ?? null,
    restoreAnchor: (id, offset) => messageList?.restore(id, offset) ?? false,
    onScrollAway: (host) => {
      if (host.scrollTop <= Math.min(480, host.clientHeight / 2)) scheduleHistory();
    },
  });
  onMount(() => onCleanup(bindTailPause(viewport, scroll.pause)));
  const hasEarlier = () => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return start() > 0 || (session !== null && facts.before(session) !== null);
  };
  const history = createMemo((previous?: { session: string | null; ids: string[]; start: number }) => {
    const ids = allEntries();
    const session = sessionIdOf(pane.target());
    const saved = pane.reading().historyStart;
    const index = saved ? ids.indexOf(saved) : -1;
    const boundary = index < 0 ? Math.max(0, ids.length - historyPageSize) : index;
    // Keep already loaded entries visible as new history arrives.
    const loaded = new Set(previous?.session === session ? previous.ids : []);
    const first = ids.findIndex((id) => loaded.has(id));
    const start = first < 0 ? boundary : Math.min(boundary, first);
    return { session, ids: ids.slice(start), start };
  });
  const start = () => history().start;
  const entries = () => history().ids;
  createEffect(() => {
    const ids = allEntries();
    const session = sessionIdOf(pane.target());
    if (session && ids.length) pane.reading().historyStart = ids[start()];
  });
  const expandHistory = async (host: HTMLElement, intent: 'earlier' | 'fill' = 'earlier') => {
    const load = historyLoad();
    const { session, branch, reading } = load;
    if (!session || !hasEarlier() || load.pending[0]() !== 'idle' || scroll.dragging()) return;
    const anchor = [...host.querySelectorAll<HTMLElement>('.conversation-step')].find(
      (node) => node.getBoundingClientRect().bottom > host.getBoundingClientRect().top,
    );
    const release = messageList?.hold(anchor);
    if (intent === 'earlier') scroll.pause();
    load.pending[1]('earlier');
    load.error[1]('');
    try {
      if (start() > 0) reading.historyStart = allEntries()[Math.max(0, start() - historyPageSize)];
      else {
        const before = facts.before(session);
        if (!branch || !before) return;
        const page = await subscriptions.history(session, branch, { kind: 'before', message_id: before });
        if (historyLoad() !== load) return;
        if (page.kind === 'history') reading.historyStart = page.messages[0]?.id;
      }
      conversation.publish();
    } catch (error) {
      load.error[1](errorDetails(error).message);
    } finally {
      requestAnimationFrame(() => {
        release?.();
        load.pending[1]('idle');
        scheduleHistory();
      });
    }
  };
  let historyFrame = 0;
  function scheduleHistory() {
    if (historyFrame) return;
    historyFrame = requestAnimationFrame(() => {
      historyFrame = 0;
      const session = sessionIdOf(pane.target());
      if (
        !session ||
        !viewOf(pane.target())?.loaded ||
        !viewport?.clientHeight ||
        !viewport.querySelector('.conversation-slot') ||
        !hasEarlier() ||
        expanding() ||
        historyError() ||
        scroll.dragging() ||
        pane.reading().jumpTo ||
        !subscriptions.isReady({ kind: 'session', session_id: session }) ||
        window.getSelection()?.toString()
      )
        return;
      const reading = pane.reading();
      if (reading.following && viewport.scrollHeight <= viewport.clientHeight + 1)
        void expandHistory(viewport, 'fill');
      else if (!reading.following && viewport.scrollTop <= Math.min(480, viewport.clientHeight / 2))
        void expandHistory(viewport);
    });
  }
  createEffect(() => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    if (session) subscriptions.identity(session);
    scheduleHistory();
  });
  onCleanup(() => cancelAnimationFrame(historyFrame));
  const gap = () => {
    conversation.version();
    const session = sessionIdOf(pane.target());
    return session
      ? entries().find((id) => id !== allEntries()[0] && facts.gapBefore(session, id))
      : undefined;
  };
  const fillGap = async () => {
    const load = historyLoad();
    const { session, branch } = load;
    const boundary = gap();
    if (!session || !branch || !boundary || load.pending[0]() !== 'idle') return;
    load.pending[1]('gap');
    load.error[1]('');
    scroll.pause();
    const release = messageList?.hold();
    try {
      await subscriptions.history(session, branch, { kind: 'before', message_id: boundary });
      if (historyLoad() === load) conversation.publish();
    } catch (error) {
      load.error[1](errorDetails(error).message);
    } finally {
      requestAnimationFrame(() => {
        release?.();
        load.pending[1]('idle');
      });
    }
  };
  const reads = createMemo(() => {
    conversation.version();
    return readGroups(
      entries().flatMap((id) => {
        const entry = facts.messages.get(id);
        return entry ? [entry] : [];
      }),
    );
  });
  const active = () => {
    conversation.version();
    return !!viewOf(pane.target());
  };

  const jumping = new Set<string>();
  createEffect(() => {
    conversation.version();
    const reading = pane.reading();
    const id = reading.jumpTo;
    if (!id) return;
    if (!allEntries().includes(id)) {
      const session = sessionIdOf(pane.target()),
        branch = session && facts.sessions.get(session)?.selected_branch_id;
      if (session && branch && viewOf(pane.target())?.loaded && !jumping.has(id)) {
        const load = historyLoad();
        jumping.add(id);
        void subscriptions
          .history(session, branch, { kind: 'anchor', message_id: id })
          .then(() => {
            if (historyLoad() === load && reading.jumpTo === id) {
              reading.historyStart = id;
              conversation.publish();
              scroll.schedule();
            }
          })
          .catch((error) => {
            if (reading.jumpTo === id) {
              reading.jumpTo = undefined;
              load.error[1](errorDetails(error).message);
            }
          })
          .finally(() => jumping.delete(id));
      }
      return;
    }
    if (!entries().includes(id)) {
      if (reading.historyStart !== id) {
        reading.historyStart = id;
        conversation.publish();
      }
      return;
    }
    scroll.schedule();
  });

  return (
    <div class="transcript-frame">
      <ScrollArea
        id={pane.domId('conversation')}
        ref={(element) => {
          viewport = element;
          pane.refs.host = element;
        }}
        class="conversation"
        tabIndex={0}
        aria-label="会话历史"
        data-pane={pane.paneId}
        data-session={sessionIdOf(pane.target()) ?? ''}
        onSizeChange={() => {
          scroll.schedule();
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
          else if (['ArrowDown', 'PageDown', 'End', ' '].includes(event.key)) scroll.interrupt();
        }}
        onWheel={(event) => {
          if (event.ctrlKey || !viewOf(pane.target())) return;
          if (event.deltaY < 0) {
            scroll.pause();
            scheduleHistory();
          } else if (event.deltaY > 0) scroll.interrupt();
        }}
      >
        <Show
          when={(() => {
            const view = viewOf(pane.target());
            return view?.pendingCopy && !interactionLocked(view);
          })()}
        >
          <Button
            class="secondary-button"
            onClick={() => {
              const origin = originOf(pane);
              if (origin) void actions.confirmCopy(origin);
            }}
          >
            确认上次复制结果
          </Button>
        </Show>
        <Show
          when={(() => {
            const view = viewOf(pane.target());
            return view?.pendingBranch && !interactionLocked(view);
          })()}
        >
          <Button
            class="secondary-button"
            onClick={() => {
              const origin = originOf(pane);
              if (origin) void actions.confirmBranch(origin);
            }}
          >
            确认上次分支结果
          </Button>
        </Show>
        <Show
          when={(() => {
            conversation.version();
            return sessionOf(pane.target())?.origin;
          })()}
        >
          {(origin) => (
            <Button
              class="secondary-button"
              onClick={() => {
                const project = projectOf(pane.target());
                if (project) actions.navigate(project, origin().session_id);
              }}
            >
              打开源会话
            </Button>
          )}
        </Show>
        <Show
          when={active()}
          fallback={
            <div class="welcome">
              <AshLogo />
              <h2>从一个想法开始</h2>
              <p>打开项目，和 Ash 一起把想法变成代码。</p>
              <div class="welcome-actions">
                <Button class="primary-button" onClick={openProjectDialog}>
                  <Icon name="folder" />
                  打开项目
                </Button>
                <IconButton
                  class="icon-button"
                  onClick={openCommandPalette}
                  aria-label="搜索会话与命令"
                  tooltip="搜索会话与命令"
                >
                  <Icon name="search" />
                </IconButton>
              </div>
              <span class="welcome-shortcut">选择左侧项目，或打开一个新目录</span>
            </div>
          }
        >
          <Show when={hasEarlier()}>
            <div class="history-loader">
              <Button
                class="text-button history-load-button"
                disabled={expanding()}
                aria-busy={expanding()}
                onClick={(event) => {
                  const host = event.currentTarget.closest<HTMLElement>('.conversation');
                  if (host) void expandHistory(host);
                }}
              >
                <Show when={expanding()} fallback={<Icon name="up" />}>
                  <Spinner />
                </Show>
                更早的记录
              </Button>
              <Show when={historyError()}>
                <span role="alert">{historyError()}</span>
              </Show>
            </div>
          </Show>
          <Show
            when={(() => {
              conversation.version();
              return !!sessionIdOf(pane.target()) && !viewOf(pane.target())?.loaded;
            })()}
          >
            <p class="resource-empty" role="status">
              <Spinner /> 正在加载会话…
            </p>
          </Show>
          <Show
            when={
              !entries().length &&
              (() => {
                conversation.version();
                return pane.target().kind === 'project' || !!viewOf(pane.target())?.loaded;
              })()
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
                  {(item) => (
                    <Button
                      class="suggestion"
                      onClick={() => {
                        const view = viewOf(pane.target());
                        if (!view) return;
                        view.setComposer('message', item.text);
                        actions.draftChanged(view);
                        pane.refs.input?.focus();
                      }}
                    >
                      <Icon name={item.icon} />
                      {item.label}
                    </Button>
                  )}
                </For>
              </div>
            </div>
          </Show>
          <MessageList
            ids={entries()}
            ref={(controls) => (messageList = controls)}
            render={(id) => {
              const initial = facts.messages.get(id)!;
              const entry = createMemo(() => {
                conversation.version();
                return facts.messages.get(id) ?? initial;
              });
              const gapHere = () => {
                conversation.version();
                const session = sessionIdOf(pane.target());
                return session && id !== allEntries()[0] && facts.gapBefore(session, id);
              };
              return (
                <>
                  <Show when={gapHere()}>
                    <Button class="text-button" disabled={gapLoading()} onClick={fillGap}>
                      {gapLoading() ? '读取中…' : '补齐这段历史'}
                    </Button>
                  </Show>
                  <MessageRow message={entry()} reads={reads()} latest={latestAssistantId() === id} />
                </>
              );
            }}
          />
        </Show>
      </ScrollArea>
      <ReturnToBottom
        onClick={() => scroll.toBottom()}
        id={pane.domId('scroll-bottom')}
        visible={!scroll.atBottom()}
      />
    </div>
  );
}
function CopyStep(props: { text: string | (() => Promise<string>) }) {
  return (
    <Show when={props.text}>
      <StepCopyButton text={props.text} />
    </Show>
  );
}
const nestedScroll = '.input-body, pre:not(.tool-scroll pre), .table-scroll, .tool-scroll';
function phaseLabel(message: Message) {
  return { compacting: 'Compacting', thinking: 'Thinking', working: 'Working' }[message.overview.phase];
}
function MessageRow(props: { message: Message; reads: ReturnType<typeof readGroups>; latest: boolean }) {
  const pane = usePane();
  const demand = facts.reader();
  demand.use(props.message.session_id, [props.message.id]);
  onCleanup(demand.release);
  const busy = () => {
    header.version();
    return (
      interactionLocked(viewOf(pane.target())) ||
      !!viewOf(pane.target())?.pendingBranch ||
      !targetReady(pane.target())
    );
  };
  const running = createMemo(() => props.message.execution?.kind === 'running');
  const startedAt = createMemo(() => Date.parse(props.message.execution?.started_at ?? ''));
  const now = createClock(() => running() && Number.isFinite(startedAt()));
  const elapsed = createMemo(() => {
    const execution = props.message.execution;
    if (execution?.kind === 'finished' && execution.result.kind === 'preserved') return '';
    const end = execution?.kind === 'finished' ? Date.parse(execution.finished_at) : now();
    return formatDuration(Math.max(0, end - startedAt()));
  });
  const result = () => {
    const e = props.message.execution;
    return e?.kind === 'finished' ? e.result : undefined;
  };
  const text = createMemo(() => messageText(props.message));
  const canCopy = () => !running() && props.message.overview.copy !== null;
  const copyText = async () => {
    const message = props.message;
    if (text()) return text();
    const cursor = message.overview.copy;
    const session = sessionIdOf(pane.target());
    if (!cursor || !session) throw new Error('复制目标不可用');
    const page = await subscriptions.process(session, message.session_id, message.id, {
      kind: 'anchor',
      cursor,
    });
    const part = page.kind === 'process' && page.parts.find((part) => part.id === cursor.part_id);
    if (!part || part.body.kind !== 'text') throw new Error('复制目标不可用');
    return part.body.text;
  };
  const userInput = () => {
    conversation.version();
    const anchor = props.message.reply_to?.message_id;
    return anchor && canRegenerateInputOrigin(facts.messages.get(anchor)?.origin);
  };
  const canRegenerate = () =>
    props.latest &&
    props.message.role === 'assistant' &&
    userInput() &&
    !running() &&
    props.message.overview.has_output;
  const hasActions = () => canCopy() || canRegenerate();
  const label = () => (running() ? phaseLabel(props.message) : resultLabel(result()));
  const groups = createMemo(() =>
    partitionParts(
      props.message.parts,
      props.message.overview.outside,
      props.reads,
      props.message.overview.user_receipts.map((receipt) => receipt.part_id),
    ),
  );
  const canToggle = createMemo(() => hasProcessContent(props.message, props.reads));
  const reading = pane.reading();
  const remembered = reading.messages.get(props.message.id);
  const messageReading: MessageReading = remembered ?? {
    scrolls: new Map<string, { top: number; left: number }>(),
  };
  let entryElement!: HTMLDivElement;
  const [disclosure, setDisclosure] = createSignal(messageReading.disclosure);
  const open = () => {
    const choice = disclosure();
    return choice?.running === running() ? choice.open : running();
  };
  onCleanup(() => {
    messageReading.disclosure = disclosure();
    reading.messages.set(props.message.id, messageReading);
  });
  const scrollKey = (element: HTMLElement) => {
    if (element.classList.contains('input-body'))
      return `input:${element.closest<HTMLElement>('[data-input]')?.dataset.input ?? props.message.id}`;
    const part = element.closest<HTMLElement>('[data-part]');
    if (!part) return;
    const section = element.closest<HTMLElement>('.tool-section');
    const call = element.closest<HTMLElement>('[data-call]');
    const owner = section ?? part;
    const detail =
      section && call
        ? `${call.dataset.call}:${section.classList.contains('tool-input') ? 'input' : 'output'}:`
        : '';
    return `${part.dataset.part}:${detail}${[...owner.querySelectorAll(nestedScroll)].indexOf(element)}`;
  };
  onMount(() => {
    const restored = new WeakSet<HTMLElement>();
    const saveScroll = (event: Event) => {
      const node = event.target as HTMLElement;
      if (!node.matches(nestedScroll)) return;
      const key = scrollKey(node);
      if (!restored.has(node) && key && messageReading.scrolls.has(key)) return;
      if (key) messageReading.scrolls.set(key, { top: node.scrollTop, left: node.scrollLeft });
    };
    entryElement.addEventListener('scroll', saveScroll, { capture: true, passive: true });
    onCleanup(() => entryElement.removeEventListener('scroll', saveScroll, true));
    // Transcript places its existing part nodes in an effect after this owner mounts.
    let frame = 0;
    const restore = () => {
      frame = 0;
      for (const element of entryElement.querySelectorAll<HTMLElement>(nestedScroll)) {
        if (restored.has(element)) continue;
        const key = scrollKey(element);
        const saved = key ? messageReading.scrolls.get(key) : undefined;
        if (saved) {
          if (element.classList.contains('scroll-viewport')) assignScroll(element, saved.top);
          else element.scrollTop = saved.top;
          element.scrollLeft = saved.left;
        }
        if (
          !saved ||
          (Math.abs(element.scrollTop - saved.top) < 1 && Math.abs(element.scrollLeft - saved.left) < 1)
        )
          restored.add(element);
      }
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(restore);
    };
    // Lazy tool results can insert their nested scrollports after the message has mounted.
    const contents = new MutationObserver(schedule);
    contents.observe(entryElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['hidden'],
    });
    schedule();
    onCleanup(() => {
      contents.disconnect();
      cancelAnimationFrame(frame);
    });
  });
  const toolCount = () => props.message.overview.tool_count;
  return (
    <div
      class="conversation-entry"
      ref={entryElement}
      data-kind={props.message.role === 'user' ? 'input' : 'output'}
      data-message={props.message.id}
      id={pane.messageDomId(props.message.id)}
      aria-busy={running()}
    >
      <Show
        when={props.message.role === 'user'}
        fallback={
          <div class="conversation-message assistant-message">
            <Show when={props.message.execution}>
              {(execution) => (
                <MessageStatus
                  label={label()}
                  running={running()}
                  failed={result()?.kind === 'failed'}
                  elapsed={elapsed()}
                  execution={execution()}
                  tools={toolCount()}
                  toggle={canToggle()}
                  open={open()}
                  onToggle={(node) => {
                    const next = !open();
                    if (next) pauseExpansion(node);
                    setDisclosure({ running: running(), open: next });
                  }}
                />
              )}
            </Show>
            <Transcript
              message={props.message}
              streaming={running()}
              reads={props.reads}
              open={open()}
              collapsible={canToggle()}
              reading={messageReading}
              groups={groups()}
            />
            <Show when={result()?.kind === 'failed' && userInput()}>
              <Button
                class="secondary-button"
                disabled={busy()}
                onClick={() => {
                  const origin = originOf(pane);
                  if (origin) void actions.branch('edit', props.message.reply_to!.message_id, origin);
                }}
              >
                重试输入
              </Button>
            </Show>
            <Show when={hasActions()}>
              <div class="message-actions">
                <Show when={canCopy()}>
                  <CopyStep text={copyText} />
                </Show>
                <Show when={canRegenerate()}>
                  <IconButton
                    variant="action"
                    aria-label="重新生成"
                    tooltip="重新生成"
                    disabled={busy()}
                    onClick={() => {
                      const origin = originOf(pane);
                      if (origin) void actions.branch('regenerate', props.message.id, origin);
                    }}
                  >
                    <Icon name="refresh" />
                  </IconButton>
                </Show>
              </div>
            </Show>
          </div>
        }
      >
        <Step
          kind="input"
          user
          actions={
            props.message.origin?.kind !== 'user' ? undefined : (
              <>
                <WithdrawInput id={props.message.id} />
                <IconButton
                  variant="action"
                  aria-label="从此消息分支"
                  tooltip="从此消息分支"
                  disabled={busy()}
                  onClick={() => {
                    const origin = originOf(pane);
                    if (origin) void actions.branch('fork', props.message.id, origin);
                  }}
                >
                  <Icon name="git" />
                </IconButton>
                <CopyStep text={inputText(inputOf(props.message))} />
              </>
            )
          }
        >
          <UserMessageBody
            origin={props.message.origin}
            mode={props.message.mode}
            parts={props.message.parts}
          />
        </Step>
      </Show>
    </div>
  );
}
function Transcript(props: {
  message: Message;
  streaming: boolean;
  reads: ReturnType<typeof readGroups>;
  open: boolean;
  collapsible: boolean;
  reading: MessageReading;
  groups: ReturnType<typeof partitionParts>;
}) {
  const pane = usePane();
  let host!: HTMLDivElement;
  const [protectionVersion, setProtectionVersion] = createSignal(0);
  // A live selection/focus leases only its continuous suffix, including across completion.
  // Once released, historical folds can discard their loaded process pages normally.
  const protection = createMemo<{ ids: readonly string[]; streaming: boolean }>(
    (previous) => {
      protectionVersion();
      void props.open; // Disclosure may change before the browser dispatches selectionchange.
      const streaming = props.streaming;
      const outside = props.groups.outside;
      if (!streaming && !previous.streaming && previous.ids.length === 0) return { ids: [], streaming };
      const selection = window.getSelection();
      const node = [...(host?.querySelectorAll<HTMLElement>(':scope .conversation-step') ?? [])].find(
        (node) =>
          !node.hidden &&
          (node.contains(document.activeElement) ||
            !!(
              selection?.rangeCount &&
              !selection.isCollapsed &&
              selection.getRangeAt(0).intersectsNode(node)
            )),
      );
      const id = node?.querySelector<HTMLElement>('[data-part]')?.dataset.part;
      const index =
        id && !outside.includes(id) ? props.message.parts.findIndex((part) => part.id === id) : -1;
      return {
        ids: index < 0 ? [] : props.message.parts.slice(index).map((part) => part.id),
        streaming,
      };
    },
    { ids: [], streaming: props.streaming },
  );
  const protectedIds = () => protection().ids;
  const protectionChanged = () => setProtectionVersion((version) => version + 1);
  // Focusout precedes focusin: do not release a suffix while focus moves within it.
  const focusLeft = () => queueMicrotask(protectionChanged);
  onMount(() => {
    document.addEventListener('selectionchange', protectionChanged);
    host.addEventListener('focusin', protectionChanged);
    host.addEventListener('focusout', focusLeft);
  });
  onCleanup(() => {
    document.removeEventListener('selectionchange', protectionChanged);
    host.removeEventListener('focusin', protectionChanged);
    host.removeEventListener('focusout', focusLeft);
  });
  const demand = facts.reader();
  onCleanup(demand.release);
  createEffect(() => {
    const session = sessionIdOf(pane.target());
    if (!session) return;
    // Keep the current execution's loaded Steps alive when its completed prefix folds.
    // Historical folds still release their pages through the existing reader lifecycle.
    if (props.open || props.streaming || protectedIds().length) demand.process(session, props.message.id);
    else demand.use(session, []);
  });
  const pages = createMemo(() => {
    conversation.version();
    return facts.processPages(props.message.id);
  });
  const target = createMemo(
    () => ({
      session: sessionIdOf(pane.target()),
      message: props.message.id,
      owner: props.message.session_id,
      observation: subscriptions.identity(sessionIdOf(pane.target()) ?? ''),
      open: props.open,
      streaming: props.streaming,
    }),
    undefined,
    {
      equals: (a, b) =>
        a.session === b.session &&
        a.message === b.message &&
        a.owner === b.owner &&
        a.observation === b.observation &&
        a.open === b.open &&
        a.streaming === b.streaming,
    },
  );
  type LoadState =
    | { kind: 'idle' }
    | { kind: 'loading'; position: ProcessPosition }
    | { kind: 'ready' }
    | { kind: 'error'; position: ProcessPosition; message: string };
  const loading = createMemo(() => ({ ...target(), state: createSignal<LoadState>({ kind: 'idle' }) }));
  const load = async (position: ProcessPosition) => {
    const state = loading();
    if (!state.session || !state.observation || state.state[0]().kind === 'loading') return;
    state.state[1]({ kind: 'loading', position });
    try {
      await subscriptions.process(state.session, state.owner, state.message, position);
      state.state[1]({ kind: 'ready' });
      if (loading() === state) conversation.publish();
    } catch (error) {
      state.state[1]({ kind: 'error', position, message: errorDetails(error).message });
    }
  };
  const restorePosition = (): ProcessPosition => {
    const reading = props.reading.processInteracted ? props.reading.process : undefined;
    return reading?.anchor && !reading.following
      ? { kind: 'anchor', cursor: reading.anchor }
      : { kind: 'latest' };
  };
  createEffect(() => {
    const state = loading();
    if (!state.open || !state.observation) return;
    const cached = untrack(pages);
    const position = untrack(restorePosition);
    const retained =
      position.kind === 'anchor'
        ? cached.some((page) => page.ids.has(position.cursor.part_id))
        : cached.some((page) => page.range.after === null);
    if (!state.streaming && retained) return;
    void untrack(() => load(position));
  });
  const before = () => pages()[0]?.range.before;
  const gaps = createMemo(() => processGaps(pages()));
  const gapControls = mapArray(
    () => (props.open ? gaps().map((gap) => gap.cursor.part_id) : []),
    (id) => ({
      id,
      content: children(() => (
        <div class="process-paging">
          <Button
            class="text-button"
            disabled={loading().state[0]().kind === 'loading'}
            onClick={() => {
              const gap = gaps().find((gap) => gap.cursor.part_id === id);
              if (gap) void load({ kind: 'after', cursor: gap.cursor });
            }}
          >
            补齐后续步骤
          </Button>
        </div>
      )),
    }),
  );
  const earlier = () => {
    const cursor = before();
    if (cursor) {
      processHost?.pause();
      void load({ kind: 'before', cursor });
    }
  };
  const failure = () => {
    const state = loading().state[0]();
    return state.kind === 'error' ? state : undefined;
  };
  const paging = children(() => (
    <Show when={props.open}>
      <div class="process-paging">
        <Show
          when={failure()}
          fallback={
            <Show
              when={loading().state[0]().kind === 'loading' && pages().length === 0}
              fallback={
                <Show when={before()}>
                  <Button
                    class="text-button"
                    disabled={loading().state[0]().kind === 'loading'}
                    onClick={earlier}
                  >
                    更早的步骤
                  </Button>
                </Show>
              }
            >
              <span role="status">正在加载过程…</span>
            </Show>
          }
        >
          {(error) => (
            <div class="read-error" role="alert">
              {error().message}{' '}
              <Button class="text-button" onClick={() => void load(error().position)}>
                重试
              </Button>
            </div>
          )}
        </Show>
      </div>
    </Show>
  ));
  // Stable Part IDs own components. Running folds retain mounted Steps in the same list.
  const byId = createMemo(() => new Map(props.message.parts.map((part) => [part.id, part])));
  const parts = mapArray(
    () => {
      const retained = new Set(props.groups.outside);
      if (!props.collapsible)
        for (const receipt of props.message.overview.user_receipts) retained.add(receipt.part_id);
      const protectedParts = new Set(protectedIds());
      return props.message.parts
        .filter((part) =>
          props.streaming || props.open || protectedParts.has(part.id)
            ? visiblePart(part, props.reads)
            : retained.has(part.id),
        )
        .map((part) => part.id);
    },
    (id) => {
      const part = () => byId().get(id);
      const content = children(() => (
        <PartStep
          sessionId={props.message.session_id}
          messageId={props.message.id}
          part={part()}
          userInputIds={
            props.message.overview.user_receipts.find((receipt) => receipt.part_id === id)?.input_ids
          }
          live={
            partIsActive(part(), props.message.overview.outside.at(-1), props.streaming) ||
            (props.streaming && !!props.reads.get(id)?.some((call) => !call.summary))
          }
          reads={props.reads}
          directory={directoryOf(pane.target())}
          expanded={pane.reading().expanded}
          thoughts={pane.reading().thoughts}
        />
      ));
      // Transcript placement owns insertion/removal, so its host can save before detaching parts.
      return { id, content };
    },
  );
  const content = createMemo(() => new Map(parts().map((part) => [part.id, part.content])));
  let processHost: ProcessHost | undefined;
  let previousPages: ReturnType<typeof pages> = [];
  let motion: ReturnType<typeof createTranscriptMotion> | undefined;
  let previous: { open: boolean; streaming: boolean; retained: readonly string[] } | undefined;
  const syncHeight = () => {
    const item = processHost;
    if (!item?.element.isConnected) return;
    const retained = [...item.element.querySelectorAll<HTMLElement>(':scope > [data-retained]')].filter(
      (node) => !node.hidden,
    );
    const gap = parseFloat(getComputedStyle(item.element).rowGap);
    const height =
      retained.reduce((sum, node) => sum + node.getBoundingClientRect().height, 0) +
      Math.max(0, retained.length - 1) * gap;
    // The timeline owns this measured geometry; Text never changes typography on folding.
    const value = `${height}px`;
    if (item.root.style.getPropertyValue('--retained-height') !== value)
      item.root.style.setProperty('--retained-height', value);
  };
  onMount(() => {
    motion = createTranscriptMotion(host);
    window.addEventListener('ash-font-change', syncHeight);
  });
  onCleanup(() => {
    window.removeEventListener('ash-font-change', syncHeight);
    motion?.dispose();
    processHost?.save();
    processHost?.dispose();
  });
  createEffect(() =>
    preserveSelection(host, () => {
      const retained = new Set(props.groups.outside);
      if (!props.collapsible)
        for (const receipt of props.message.overview.user_receipts) retained.add(receipt.part_id);
      const next = { open: props.open, streaming: props.streaming, retained: [...retained] };
      const opening = previous?.open === false && next.open;
      const disclosureChanged = previous?.streaming === next.streaming && previous.open !== next.open;
      const membershipChanged =
        previous &&
        (previous.streaming !== next.streaming ||
          previous.retained.length !== next.retained.length ||
          next.retained.some((id, index) => id !== previous!.retained[index]));
      const layoutBefore = disclosureChanged ? motion?.capture() : undefined;
      if (membershipChanged && !disclosureChanged) motion?.cancel();
      previous = next;
      const nodesFor = (id: string) => stepElements(content().get(id));
      const retainedNodes = [...new Set([...retained, ...protectedIds()])].flatMap(nodesFor);
      const selection = window.getSelection();
      const readingCurrent =
        !pane.reading().following ||
        !!(selection?.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(host));
      const restoreReading =
        readingCurrent && !disclosureChanged ? transferReading(host, retainedNodes) : undefined;
      const showProcess = props.open && props.collapsible;
      let item = processHost;
      if (!item) {
        let current: ProcessHost;
        current = createProcessHost(
          props.reading.process,
          (position) => {
            const element = current.element;
            const rect = element.getBoundingClientRect();
            const node = [...element.querySelectorAll<HTMLElement>('[data-part]')].find(
              (entry) =>
                !entry.closest<HTMLElement>('.conversation-step')?.hidden &&
                entry.getBoundingClientRect().top < rect.bottom &&
                entry.getBoundingClientRect().bottom > rect.top,
            );
            props.reading.process = {
              ...position,
              anchor: node?.dataset.part
                ? {
                    session_id: props.message.session_id,
                    message_id: props.message.id,
                    part_id: node.dataset.part,
                    confirmed_through: props.message.overview.copy?.confirmed_through ?? null,
                  }
                : undefined,
              offset: node ? node.getBoundingClientRect().top - rect.top : undefined,
            };
          },
          () => {
            props.reading.processInteracted = true;
          },
          () => {
            if (props.open && before() && loading().state[0]().kind === 'ready') earlier();
          },
          syncHeight,
        );
        item = current;
        processHost = item;
        host.append(item.root);
      }
      const element = item.element;
      const rect = element.getBoundingClientRect();
      const anchor = [...element.querySelectorAll<HTMLElement>(':scope > .conversation-step')].find(
        (node) => !node.hidden && node.getBoundingClientRect().bottom > rect.top,
      );
      const top = anchor?.getBoundingClientRect().top;
      const currentPages = pages();
      const pageChanged =
        currentPages.length !== previousPages.length ||
        currentPages.some((page, index) => page !== previousPages[index]);
      previousPages = currentPages;
      const gapsById = new Map(gapControls().map((gap) => [gap.id, gap.content]));
      const timeline = [
        ...parts().map((part) => ({
          position: byId().get(part.id)!.position,
          nodes: nodesFor(part.id),
          id: part.id,
        })),
        ...(showProcess
          ? gaps().map((gap) => ({
              position: gap.position - 0.5,
              nodes: stepElements(gapsById.get(gap.cursor.part_id)),
              id: undefined,
            }))
          : []),
      ].sort((a, b) => a.position - b.position);
      // Save the old visible geometry before hiding completed steps.
      if (!showProcess && item.opened()) item.save();
      const protectedParts = new Set(protectedIds());
      for (const entry of timeline) {
        for (const node of entry.nodes) {
          // Expanded history stays scrollable even when selected. The lease only
          // contributes natural retained height when folding would otherwise hide it.
          const keep = !!(
            entry.id &&
            (retained.has(entry.id) || (!showProcess && protectedParts.has(entry.id)))
          );
          node.toggleAttribute('data-process', !keep);
          node.toggleAttribute('data-retained', keep);
          node.hidden = !showProcess && !keep;
        }
      }
      // Every Part keeps this one parent: adding pages never reparents current work.
      place(element, [
        ...element.querySelectorAll(':scope > .scroll-overlay'),
        ...(showProcess ? stepElements(paging) : []),
        ...timeline.flatMap((entry) => entry.nodes),
      ]);
      item.root.dataset.collapsed = showProcess ? 'false' : 'true';
      const saved = props.reading.process;
      if (opening && saved?.following === false) item.restore(saved);
      if (showProcess && !item.following()) {
        const savedNode =
          (opening || pageChanged) &&
          saved?.anchor &&
          [...element.querySelectorAll<HTMLElement>('[data-part]')].find(
            (node) => node.dataset.part === saved.anchor!.part_id,
          );
        if (savedNode && saved?.offset !== undefined)
          assignScroll(
            element,
            element.scrollTop + savedNode.getBoundingClientRect().top - rect.top - saved.offset,
          );
        else if (!opening && anchor?.isConnected && !anchor.hidden && top !== undefined)
          assignScroll(element, element.scrollTop + anchor.getBoundingClientRect().top - top);
        else if (opening && saved) assignScroll(element, saved.top);
      }
      item.sync(showProcess, props.streaming, {
        keepVisible: !showProcess && timeline.some((entry) => entry.nodes.some((node) => !node.hidden)),
        reveal: opening && showProcess,
        resume: opening && saved?.following === false,
      });
      syncHeight();
      if (props.streaming || pages().length) item.settle();
      restoreReading?.();
      const resize = layoutBefore && !restoreReading ? motion?.play(layoutBefore) : undefined;
      if (opening) {
        const reveal = () => revealExpansion(host.closest('.conversation-entry'));
        if (resize) void resize.finished.then(reveal, () => {});
        else reveal();
      }
    }),
  );
  return <div class={`transcript ${styles.transcript}`} ref={host} />;
}
function stepElements(content?: ReturnType<typeof children>) {
  if (!content) return [];
  content();
  return content.toArray().filter((node): node is HTMLElement => node instanceof HTMLElement);
}
function transferReading(viewport: HTMLElement, candidates: readonly HTMLElement[]) {
  const conversation = viewport.closest<HTMLElement>('.conversation');
  if (!conversation) return;
  const frame = viewport.getBoundingClientRect();
  const outer = conversation.getBoundingClientRect();
  const anchor = candidates.find((node) => {
    const rect = node.getBoundingClientRect();
    return rect.bottom > Math.max(frame.top, outer.top) && rect.top < Math.min(frame.bottom, outer.bottom);
  });
  if (!anchor) return;
  const top = anchor.getBoundingClientRect().top;
  pauseExpansion(conversation);
  return () => assignScroll(conversation, conversation.scrollTop + anchor.getBoundingClientRect().top - top);
}
function place(parent: HTMLElement, nodes: Node[]) {
  const retained = new Set(nodes);
  let cursor = parent.firstChild;
  for (const node of nodes) {
    // Removed predecessors do not change the relative order of the surviving nodes.
    while (cursor && !retained.has(cursor)) cursor = cursor.nextSibling;
    if (cursor === node) {
      cursor = node.nextSibling;
      continue;
    }
    if (node.isConnected && parent.isConnected) parent.moveBefore(node, cursor);
    else parent.insertBefore(node, cursor);
  }
  for (const node of Array.from(parent.childNodes)) if (!retained.has(node)) node.remove();
}
type ProcessHost = ReturnType<typeof createProcessHost>;
function createProcessHost(
  saved: ProcessReading | undefined,
  remember: (position: ProcessReading) => void,
  activate: () => void,
  loadEarlier: () => void,
  resized: () => void,
) {
  const root = document.createElement('div');
  root.className = `process-frame ${styles.processFrame}`;
  let element!: HTMLDivElement;
  let stick = saved?.following ?? true;
  // Process parts move imperatively; dispose this scrollport with its host.
  const disposeScroll = render(
    () => (
      <ScrollArea
        class={`process-window ${styles.processWindow}`}
        ref={(node) => (element = node)}
        onScrollDragChange={(dragging) => {
          if (dragging) pause();
        }}
      />
    ),
    root,
  );
  let scrollTop = saved?.top ?? 0;
  let measuredEnd = 0;
  let frame = 0;
  let following = false;
  let wasOpen = false;
  let savedAnchor = saved?.following === false ? saved.anchor?.part_id : undefined;
  let anchor: number | 'end' | undefined = savedAnchor ? undefined : saved?.top;
  const save = () => {
    // Pending restoration is authoritative until this host reaches its remembered position.
    if (
      wasOpen &&
      element.isConnected &&
      !root.hidden &&
      root.dataset.collapsed !== 'true' &&
      !savedAnchor &&
      anchor === undefined
    )
      remember({ top: element.scrollTop, following: stick });
  };
  const pause = () => {
    savedAnchor = undefined;
    anchor = undefined;
    stick = false;
    activate();
    save();
  };
  const releasePause = bindTailPause(element, pause);
  const interruptRestore = () => {
    if (!savedAnchor && anchor === undefined) return;
    savedAnchor = undefined;
    anchor = undefined;
    save();
  };
  const navigate = (event: KeyboardEvent) => {
    if (['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '].includes(event.key))
      interruptRestore();
  };
  // Reader intent wins even before a pending page arrives or native scrolling changes top.
  const gestures = ['wheel', 'touchstart', 'pointerdown'] as const;
  for (const gesture of gestures) element.addEventListener(gesture, interruptRestore, { passive: true });
  element.addEventListener('keydown', navigate);
  const toggle = (event: MouseEvent) => {
    const control = event.target instanceof Element ? event.target.closest('button[aria-expanded]') : null;
    if (control?.closest('.process-window') === element) pauseExpansion(control as HTMLElement);
  };
  // Both opening and closing a disclosure are reading actions, including keyboard clicks.
  element.addEventListener('click', toggle, true);
  let measuredWidth = 0;
  let measureFrame = 0;
  const pendingSizes = new Map<Element, ResizeObserverEntry>();
  const measured = new Set<Element>();
  const changedContent = new Set<Element>();
  const invalidateSizes = () => {
    for (const node of measured) changedContent.add(node);
    if (!measureFrame) measureFrame = requestAnimationFrame(measureSizes);
  };
  const measureSizes = () => {
    measureFrame = 0;
    const entries = [...pendingSizes.values()];
    pendingSizes.clear();
    const width = entries.find((entry) => entry.target === element)?.contentBoxSize[0]?.inlineSize;
    const changedWidth = width !== undefined && width > 0 && Math.abs(width - measuredWidth) > 0.5;
    if (changedWidth) {
      measuredWidth = width;
      // Cached intrinsic heights belong to the old line width. Read natural sizes once on resize.
      for (const node of measured) changedContent.add(node);
    }
    for (const node of changedContent) node.removeAttribute('data-measured');
    const updates = [
      ...[...changedContent]
        .filter((node) => node.parentElement === element)
        .map((node) => ({
          node: node as HTMLElement,
          height: node.getBoundingClientRect().height,
        })),
      ...entries
        .filter((entry) => entry.target !== element && !changedContent.has(entry.target))
        .map((entry) => ({ node: entry.target as HTMLElement, height: entry.borderBoxSize[0]?.blockSize })),
    ];
    changedContent.clear();
    for (const { node, height } of updates) {
      if (!height) continue; // A collapsed process must not overwrite remembered sizes with zero.
      const value = `${height}px`;
      if (node.style.getPropertyValue('--step-height') !== value)
        node.style.setProperty('--step-height', value);
      node.dataset.measured = '';
    }
    resized();
  };
  const sizes = new ResizeObserver((entries) => {
    for (const entry of entries) pendingSizes.set(entry.target, entry);
    // Write retained geometry in the existing measurement frame, not during RO delivery.
    if (!measureFrame) measureFrame = requestAnimationFrame(measureSizes);
  });
  // Offscreen intrinsic sizes do not notice lazy result insertion or disclosure changes.
  const contents = new MutationObserver((records) => {
    for (const record of records) {
      const target = record.target instanceof Element ? record.target : record.target.parentElement;
      const step = target?.closest('.conversation-step');
      if (step?.parentElement === element) changedContent.add(step);
    }
    if (changedContent.size && !measureFrame) measureFrame = requestAnimationFrame(measureSizes);
  });
  contents.observe(element, {
    childList: true,
    characterData: true,
    subtree: true,
    attributes: true,
    attributeFilter: ['hidden', 'data-process'],
  });
  sizes.observe(element);
  window.addEventListener('ash-font-change', invalidateSizes);
  const follow = () => {
    frame = 0;
    if (!following || !stick) return;
    const selection = window.getSelection();
    if (selection?.rangeCount && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(element))
      return;
    assignScroll(element, element.scrollHeight);
  };
  const onScroll = () => {
    if (!element.isConnected || root.hidden || root.dataset.collapsed === 'true') return;
    const top = element.scrollTop;
    const end = Math.max(0, element.scrollHeight - element.clientHeight);
    const resized = Math.abs(end - measuredEnd) > 1;
    measuredEnd = end;
    const placed = placedScroll(element);
    // Disclosure sizing can clamp a scroll position to an intermediate bottom. Like the
    // outer conversation, only movement through stable geometry can resume following.
    if (top !== scrollTop && !placed && !resized) {
      savedAnchor = undefined;
      anchor = undefined;
      stick = end - top <= 24;
      activate();
    }
    scrollTop = top;
    save();
    if (!stick && top <= Math.min(180, element.clientHeight / 2)) loadEarlier();
  };
  // The window cannot scroll until it is inserted. Apply the pending position before paint.
  const settle = () => {
    if (!element.isConnected || root.hidden || root.dataset.collapsed === 'true') return;
    if (savedAnchor) {
      const node = [...element.querySelectorAll<HTMLElement>('[data-part]')].find(
        (node) => node.dataset.part === savedAnchor,
      );
      if (!node) return;
      assignScroll(
        element,
        element.scrollTop +
          node.getBoundingClientRect().top -
          element.getBoundingClientRect().top -
          (saved?.offset ?? 0),
      );
      savedAnchor = undefined;
      return;
    }
    if (anchor === undefined) return;
    const top = anchor === 'end' ? element.scrollHeight : anchor;
    assignScroll(element, top);
    const placed =
      anchor === 'end'
        ? element.scrollHeight - element.clientHeight - element.scrollTop <= 1
        : Math.abs(element.scrollTop - anchor) <= 1;
    if (!placed) return;
    anchor = undefined;
  };
  element.addEventListener('scroll', onScroll);
  return {
    root,
    element,
    following: () => stick,
    opened: () => wasOpen,
    pause,
    save,
    restore(position: ProcessReading) {
      saved = position;
      stick = position.following;
      savedAnchor = position.anchor?.part_id;
      anchor = savedAnchor ? undefined : position.top;
    },
    sync(
      open: boolean,
      streaming: boolean,
      options?: { keepVisible?: boolean; resume?: boolean; reveal?: boolean },
    ) {
      const opening = (open && !wasOpen) || options?.reveal;
      if (!open) anchor = undefined;
      wasOpen = open;
      for (const node of measured) {
        if (node.parentElement === element) continue;
        sizes.unobserve(node);
        pendingSizes.delete(node);
        measured.delete(node);
      }
      for (const node of element.querySelectorAll(':scope > .conversation-step')) {
        if (measured.has(node)) continue;
        measured.add(node);
        sizes.observe(node);
      }
      root.hidden = !open && !options?.keepVisible;
      root.dataset.collapsed = !open && options?.keepVisible ? 'true' : 'false';
      following = open && streaming;
      if (opening && !options?.resume && anchor === undefined && !savedAnchor) {
        stick = true;
        anchor = 'end';
      }
      if (!following) return;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        frame = 0;
        follow();
      });
    },
    settle,
    dispose() {
      sizes.disconnect();
      contents.disconnect();
      window.removeEventListener('ash-font-change', invalidateSizes);
      changedContent.clear();
      cancelAnimationFrame(measureFrame);
      pendingSizes.clear();
      cancelAnimationFrame(frame);
      element.removeEventListener('scroll', onScroll);
      for (const gesture of gestures) element.removeEventListener(gesture, interruptRestore);
      element.removeEventListener('keydown', navigate);
      element.removeEventListener('click', toggle, true);
      releasePause();
      disposeScroll();
      root.remove();
    },
  };
}
