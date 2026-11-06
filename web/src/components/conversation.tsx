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
import { WithdrawInput } from './withdraw-input';
import { Tooltip, TooltipTrigger } from './tooltip';
import { conversation, facts, header, interactionLocked } from '../store';
import { usePane, type PaneBinding } from '../session-context';
import { historyPageSize, type MessageReading, type ProcessReading } from '../pane-state';
import { directoryOf, projectOf, sessionIdOf, sessionOf, targetReady, viewOf } from '../pane-target';
import { inputText, inputOf, messageText } from '../state';
import { actions } from '../actions';
import { openCommandPalette, openProjectDialog } from '../overlays';
import { readGroups } from '../tool-display';
import type { Message, MessageResult, ProcessPosition } from '../protocol';
import { shortNumber, formatTokensPerSecond, formatDuration } from '../format';
import { Icon, Spinner } from './icon';
import { ScrollArea } from './scroll-area';
import { MessageList, type MessageListControls } from './message-list';
import { AshLogo } from './brand';
import { PartStep, Step } from './step';
import { UserMessageBody } from './input-detail';
import { partitionParts, partIsActive } from '../message-parts';
import { processGaps } from '../process-ranges';
import { assignScroll, bindTailPause, placedScroll, preserveSelection, revealExpansion } from '../reading';
import { createClock } from '../clock';
import { createConversationScroll } from '../conversation-scroll';

function originOf(pane: PaneBinding) {
  const view = viewOf(pane.target());
  return view ? { paneId: pane.paneId, view } : null;
}
import { subscriptions } from '../subscriptions';
import { errorDetails } from '../api';
import { toast } from './feedback';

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
          if (event.target === viewport && ['ArrowUp', 'PageUp', 'Home'].includes(event.key)) scroll.pause();
        }}
        onWheel={(event) => {
          if (event.deltaY < 0 && viewOf(pane.target())) {
            scroll.pause();
            scheduleHistory();
          }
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
              if (origin) actions.confirmCopy(origin);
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
              if (origin) actions.confirmBranch(origin);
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
                  if (host) expandHistory(host);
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
      <IconButton
        onClick={scroll.toBottom}
        id={pane.domId('scroll-bottom')}
        class="scroll-bottom"
        classList={{ hidden: scroll.atBottom() }}
        type="button"
        aria-label="回到底部"
      >
        <Icon name="down" />
      </IconButton>
    </div>
  );
}
function CopyStep(props: { text: string | (() => Promise<string>) }) {
  return (
    <Show when={props.text}>
      <IconButton
        class="step-action"
        aria-label="复制"
        tooltip="复制"
        onClick={async () => {
          try {
            await actions.copyText(typeof props.text === 'string' ? props.text : await props.text());
          } catch (error) {
            toast(errorDetails(error).message);
          }
        }}
      >
        <Icon name="copy" />
      </IconButton>
    </Show>
  );
}
const nestedScroll = 'pre:not(.tool-scroll pre), .table-scroll, .tool-scroll';
function resultLabel(result?: MessageResult): string {
  switch (result?.kind) {
    case 'failed':
      return `Failed: ${result.error}`;
    case 'cancelled':
      return 'Cancel';
    case 'interrupted':
      return 'Interrupted';
    case 'truncated':
      return 'Truncated';
    case 'stopped':
      return result.reason === 'max_tokens' ? 'Limit reached' : 'Worked';
    case 'yielded':
      return 'Worked';
    case 'preserved':
      return 'History prefix';
    case undefined:
      return '';
  }
}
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
    return anchor && facts.messages.get(anchor)?.origin?.kind === 'user';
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
    partitionParts(props.message.parts, props.message.overview.outside, props.reads),
  );
  const canToggle = () => props.message.overview.process_count > 0;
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
          if (element.classList.contains('tool-scroll')) assignScroll(element, saved.top);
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
                <StatusContent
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
                    setDisclosure({ running: running(), open: next });
                    if (next) revealExpansion(node.closest('.conversation-entry'));
                  }}
                />
              )}
            </Show>
            <Transcript
              message={props.message}
              streaming={running()}
              reads={props.reads}
              open={open()}
              reading={messageReading}
              groups={groups()}
            />
            <Show when={result()?.kind === 'failed' && userInput()}>
              <Button
                class="secondary-button"
                disabled={busy()}
                onClick={() => {
                  const origin = originOf(pane);
                  if (origin) actions.branch('edit', props.message.reply_to!.message_id, origin);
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
                    class="step-action"
                    aria-label="重新生成"
                    tooltip="重新生成"
                    disabled={busy()}
                    onClick={() => {
                      const origin = originOf(pane);
                      if (origin) actions.branch('regenerate', props.message.id, origin);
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
                  class="step-action"
                  aria-label="从此消息分支"
                  tooltip="从此消息分支"
                  disabled={busy()}
                  onClick={() => {
                    const origin = originOf(pane);
                    if (origin) actions.branch('fork', props.message.id, origin);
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
function StatusContent(props: {
  label: string;
  running: boolean;
  failed: boolean;
  elapsed: string;
  execution: NonNullable<Message['execution']>;
  tools: number;
  toggle: boolean;
  open: boolean;
  onToggle: (node: HTMLElement) => void;
}) {
  return (
    <Tooltip content={props.open ? '收起过程' : '展开过程'} disabled={!props.toggle}>
      <TooltipTrigger
        as={Button}
        class="message-status"
        classList={{ 'message-status-toggle': props.toggle }}
        disabled={!props.toggle}
        aria-expanded={props.toggle ? props.open : undefined}
        aria-label={props.toggle ? (props.open ? '收起过程' : '展开过程') : undefined}
        onClick={(event) => props.toggle && props.onToggle(event.currentTarget)}
      >
        <span
          class="message-result"
          classList={{
            'text-shimmer': props.running,
            'message-complete': props.label === 'Worked',
            'message-error': props.failed,
          }}
          role={props.failed ? 'alert' : 'status'}
        >
          {props.label}
        </span>
        <span class="message-stats" aria-label="执行统计">
          <Show when={props.elapsed}>
            <span role="timer">{props.elapsed}</span>
          </Show>
          <Show when={props.execution.usage.input_tokens > 0}>
            <span>{shortNumber(props.execution.usage.input_tokens)} in</span>
          </Show>
          <Show when={props.execution.usage.output_tokens > 0}>
            <span>{shortNumber(props.execution.usage.output_tokens)} out</span>
          </Show>
          <Show when={props.tools > 0}>
            <span>{shortNumber(props.tools)} tools</span>
          </Show>
          <Show when={props.execution.usage.output_tokens > 0 && props.execution.usage.generation_ms > 0}>
            <span>
              {formatTokensPerSecond(
                props.execution.usage.output_tokens,
                props.execution.usage.generation_ms,
              )}{' '}
              tok/s
            </span>
          </Show>
        </span>
      </TooltipTrigger>
    </Tooltip>
  );
}
function Transcript(props: {
  message: Message;
  streaming: boolean;
  reads: ReturnType<typeof readGroups>;
  open: boolean;
  reading: MessageReading;
  groups: ReturnType<typeof partitionParts>;
}) {
  const pane = usePane();
  const demand = facts.reader();
  onCleanup(demand.release);
  createEffect(() => {
    const session = sessionIdOf(pane.target());
    if (!session) return;
    if (props.open) demand.process(session, props.message.id);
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
    const id = props.reading.activeProcessSegment;
    const reading = id === undefined ? undefined : props.reading.processSegments?.get(id);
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
      processHosts.get('')?.pause();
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
  // Parts own their components; changing process groups only moves their existing nodes.
  const byId = createMemo(() => new Map(props.message.parts.map((part) => [part.id, part])));
  const parts = mapArray(
    () => [...props.groups.outside, ...(props.open ? props.groups.process : [])],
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
          live={partIsActive(part(), props.message.overview.outside.at(-1), props.streaming)}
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
  const processHosts = new Map<string, ProcessHost>();
  let previousPages: ReturnType<typeof pages> = [];
  let host!: HTMLDivElement;
  onCleanup(() => {
    for (const item of processHosts.values()) {
      item.save();
      item.dispose();
    }
  });
  // A steer stays inside this process window and folds with it. Hiding it on collapse
  // is acceptable; a second window would split the turn around the user message.
  createEffect(() =>
    preserveSelection(host, () => {
      const nodesFor = (ids: readonly string[]) => ids.flatMap((id) => stepElements(content().get(id)));
      const receipts = [...props.message.overview.user_receipts].sort((a, b) => a.position - b.position);
      const receiptIds = new Set(receipts.map((receipt) => receipt.part_id));
      const gapContent = new Map(gapControls().map((gap) => [gap.id, gap.content]));
      const collapsible = props.message.overview.process_count > 0;
      const showProcess = props.open && collapsible;
      const timeline = [
        ...(showProcess
          ? props.groups.process.map((id) => ({
              position: byId().get(id)!.position,
              nodes: nodesFor([id]),
            }))
          : []),
        ...receipts.map((receipt) => ({
          position: receipt.position,
          nodes: nodesFor([receipt.part_id]),
        })),
        ...(showProcess
          ? gaps().map((gap) => ({
              position: gap.position - 0.5,
              nodes: stepElements(gapContent.get(gap.cursor.part_id)),
            }))
          : []),
      ].sort((a, b) => a.position - b.position);
      const currentPages = pages();
      const pageChanged =
        currentPages.length !== previousPages.length ||
        currentPages.some((page, index) => page !== previousPages[index]);
      previousPages = currentPages;
      const ordered: Node[] = [];
      const used = new Set<string>();
      if (showProcess || timeline.some((entry) => entry.nodes.length)) {
        let item = processHosts.get('');
        if (!item) {
          let current: ProcessHost;
          current = createProcessHost(
            props.reading.processSegments?.get(''),
            (position) => {
              const element = current.element;
              const rect = element.getBoundingClientRect();
              const node = [...element.querySelectorAll<HTMLElement>('[data-part]')].find(
                (entry) =>
                  entry.getBoundingClientRect().top < rect.bottom &&
                  entry.getBoundingClientRect().bottom > rect.top,
              );
              const previous = props.reading.processSegments?.get('');
              const reading = {
                ...previous,
                ...position,
                ...(node?.dataset.part
                  ? {
                      anchor: {
                        session_id: props.message.session_id,
                        message_id: props.message.id,
                        part_id: node.dataset.part,
                        confirmed_through: props.message.overview.copy?.confirmed_through ?? null,
                      },
                      offset: node.getBoundingClientRect().top - rect.top,
                    }
                  : {}),
              };
              (props.reading.processSegments ??= new Map()).set('', reading);
            },
            () => {
              props.reading.activeProcessSegment = '';
            },
            () => {
              if (before() && loading().state[0]().kind === 'ready') earlier();
            },
          );
          item = current;
          processHosts.set('', item);
        }
        used.add('');
        // Connect a new host before moving focused steps so place() can preserve their state.
        if (!item.root.isConnected) host.append(item.root);
        const opening = showProcess && !item.opened();
        if (!showProcess && item.opened()) item.save();
        item.root.dataset.collapsed = showProcess ? 'false' : 'true';
        const element = item.element;
        const rect = element.getBoundingClientRect();
        const anchor = [...element.querySelectorAll<HTMLElement>('.conversation-step')].find(
          (node) => node.getBoundingClientRect().bottom > rect.top,
        );
        const top = anchor?.getBoundingClientRect().top;
        place(element, [
          ...element.querySelectorAll(':scope > .scroll-overlay'),
          ...(showProcess ? stepElements(paging) : []),
          ...timeline.flatMap((entry) => entry.nodes),
        ]);
        const saved = props.reading.processSegments?.get('');
        if (showProcess && !item.following()) {
          const retained =
            (opening || pageChanged) &&
            saved?.anchor &&
            [...element.querySelectorAll<HTMLElement>('[data-part]')].find(
              (node) => node.dataset.part === saved.anchor!.part_id,
            );
          if (retained && saved?.offset !== undefined)
            assignScroll(
              element,
              element.scrollTop + retained.getBoundingClientRect().top - rect.top - saved.offset,
            );
          else if (!opening && anchor?.isConnected && top !== undefined)
            assignScroll(element, element.scrollTop + anchor.getBoundingClientRect().top - top);
          else if (opening && saved) assignScroll(element, saved.top);
        }
        item.sync(showProcess, props.streaming, {
          // Receipts without a process stay visible. A collapsible process hides them too.
          keepVisible: !showProcess && !collapsible,
          resume: opening && saved?.following === false,
        });
        ordered.push(item.root);
      }
      ordered.push(
        ...props.groups.outside
          .filter((id) => !receiptIds.has(id))
          .map((id) => ({ position: byId().get(id)?.position ?? 0, nodes: nodesFor([id]) }))
          .sort((a, b) => a.position - b.position)
          .flatMap((entry) => entry.nodes),
      );
      // Save disappearing hosts before placement detaches their measurable scrollports.
      for (const [key, item] of processHosts) if (!used.has(key)) item.save();
      place(host, ordered);
      for (const [key, item] of processHosts) {
        if (!used.has(key)) {
          item.dispose();
          processHosts.delete(key);
        }
      }
      if (used.size && pages().length) for (const item of processHosts.values()) item.settle();
    }),
  );
  return <div class="transcript" ref={host} />;
}
function stepElements(content?: ReturnType<typeof children>) {
  if (!content) return [];
  content();
  return content.toArray().filter((node): node is HTMLElement => node instanceof HTMLElement);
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
  for (const node of [...parent.childNodes]) if (!retained.has(node)) node.remove();
}
type ProcessHost = ReturnType<typeof createProcessHost>;
function createProcessHost(
  saved: ProcessReading | undefined,
  remember: (position: ProcessReading) => void,
  activate: () => void,
  loadEarlier: () => void,
) {
  const root = document.createElement('div');
  root.className = 'process-frame';
  let element!: HTMLDivElement;
  let stick = saved?.following ?? true;
  // Process parts move imperatively; dispose this scrollport with its host.
  const disposeScroll = render(
    () => (
      <ScrollArea
        class="process-window"
        ref={(node) => (element = node)}
        onScrollDragChange={(dragging) => {
          if (dragging) pause();
        }}
      />
    ),
    root,
  );
  let scrollTop = saved?.top ?? 0;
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
    stick = false;
    activate();
    save();
  };
  const releasePause = bindTailPause(element, pause);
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
  };
  const sizes = new ResizeObserver((entries) => {
    for (const entry of entries) pendingSizes.set(entry.target, entry);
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
    attributeFilter: ['hidden'],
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
    // Opening and tail-follow place the window themselves. Only the reader changes following.
    if (top !== scrollTop && !placedScroll(element)) {
      stick = element.scrollHeight - element.clientHeight - top <= 24;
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
  const onWheel = (event: WheelEvent) => {
    const upward = event.deltaY < 0;
    const atTop = element.scrollTop <= 0;
    const atBottom = element.scrollHeight - element.clientHeight - element.scrollTop <= 1;
    if (following && ((upward && !atTop) || (!upward && !atBottom))) event.stopPropagation();
  };
  element.addEventListener('scroll', onScroll);
  element.addEventListener('wheel', onWheel, { passive: true });
  return {
    root,
    element,
    following: () => stick,
    opened: () => wasOpen,
    pause,
    save,
    sync(open: boolean, streaming: boolean, options?: { keepVisible?: boolean; resume?: boolean }) {
      const opening = open && !wasOpen;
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
      element.removeEventListener('wheel', onWheel);
      releasePause();
      disposeScroll();
      root.remove();
    },
  };
}
