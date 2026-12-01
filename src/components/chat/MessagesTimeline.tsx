import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ReactNode } from "react";
import {
  ArrowRightLeft,
  Brain,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Eye,
  GitBranch,
  Globe,
  Layers,
  LogIn,
  MessageSquare,
  Pencil,
  Search,
  SquareTerminal,
  ToggleLeft,
  Trash2,
  RotateCcw,
  ShieldCheck,
  TriangleAlert,
  Wrench,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { useRouter } from "@tanstack/react-router";
import { readImageDataUrl, runsDispatch } from "../../lib/ipc";
import {
  formatTime as formatClock,
  localizeIpcError,
  plural,
  translate,
  useT,
} from "../../lib/i18n";
import { useRunsStore } from "../../stores/runs";
import { useThreadTimeline, type TimelineRow } from "../../stores/threadTimeline";
import { useSubagentsStore, isTaskActive, useThreadSubagents } from "../../stores/subagents";
import { SubagentCard } from "./SubagentCard";
import { SubagentGroupCard } from "./SubagentGroupCard";
import { NativeSubagentCard } from "./NativeSubagentCard";
import {
  loadHistoryImageBytes,
  useUserImageSources,
  userImageSource,
  type LoadedImage,
} from "./userImageSources";
import {
  collectNativeSubagents,
  isNativeSubagentItem,
  nativeSubagentInfo,
} from "../../lib/nativeSubagents";
import type { DelegatedTask, ImageInput, RunStatus, TranscriptImage } from "../../lib/types";
import { useThreadsStore } from "../../stores/threads";
import { useSettingsStore } from "../../stores/settings";
import { useDraftsStore } from "../../stores/drafts";
import { useUiStore } from "../../stores/ui";
import type {
  ApprovalRequest,
  ChatItem,
  CompactionChatItem,
  RunView,
  ThoughtChatItem,
  ToolChatItem,
} from "../../stores/runs";
import type { PlanEntry } from "../../lib/types";
import { runsRespondPermission } from "../../lib/ipc";
import {
  deriveToolTitle,
  normalizeToolKind,
  numberedExcerpt,
  thoughtPreview,
  toolCommand,
  toolLineRange,
  toolOutputText,
  toolPath,
  toolQuery,
} from "../../lib/toolDetails";
import { Button } from "../ui/button";
import { matchesBinding } from "../../lib/hotkeys";
import { useGitStore } from "../../stores/git";
import Markdown from "./Markdown";
import { ThreadSearchBar } from "./ThreadSearchBar";
import { HistoryTicks, type HistoryTick } from "./HistoryTicks";

/** Tool kinds that change the worktree: the scrubber marks those turns. */
const HISTORY_EDIT_KINDS = new Set(["edit", "delete", "move"]);

/**
 * A finished RunView keeps its identity, so its edit scan stays warm while a
 * later run streams; only the live view is scanned again.
 */
const editsByView = new WeakMap<RunView, boolean>();

function viewHasEditTool(view: RunView): boolean {
  const cached = editsByView.get(view);
  if (cached !== undefined) return cached;
  const edited = view.items.some(
    (item) => item.type === "tool" && HISTORY_EDIT_KINDS.has(normalizeToolKind(item)),
  );
  editsByView.set(view, edited);
  return edited;
}

const TOOL_ICONS: Record<string, LucideIcon> = {
  read: Eye,
  edit: Pencil,
  delete: Trash2,
  move: ArrowRightLeft,
  search: Search,
  execute: SquareTerminal,
  think: Brain,
  fetch: Globe,
  switch_mode: ToggleLeft,
  other: Wrench,
};

function toolIcon(kind: string): LucideIcon {
  return TOOL_ICONS[kind] ?? Wrench;
}

const STOP_REASON_KEYS: Record<string, string> = {
  end_turn: "chat.stop.endTurn",
  cancelled: "chat.stop.cancelled",
  refusal: "chat.stop.refused",
  max_tokens: "chat.stop.maxTokens",
  max_turn_requests: "chat.stop.maxTurnRequests",
};

const NOTICE_LEVEL_CLASSES: Record<string, string> = {
  warning: "text-warning",
  error: "text-danger",
};

/** Tail-window size for long transcripts (§6.5 60 fps budget). */
const TRANSCRIPT_WINDOW = 300;

/** ~12 lines, but never more than half the chat viewport (min 8 lines). */
export function computeUserClampHeight(viewportHeight: number): number {
  const halfViewport = viewportHeight > 0 ? Math.floor(viewportHeight * 0.5) : 264;
  return Math.min(264, Math.max(176, halfViewport));
}

export function MessagesTimeline({ threadId }: { threadId?: string }) {
  const t = useT();
  const { runs, views, entries, activeRun, view } = useThreadTimeline(threadId);
  const runId = activeRun?.id;
  const pendingUser = useRunsStore((s) => (threadId ? s.pendingUserByThread[threadId] : undefined));
  const subagents = useThreadSubagents(threadId);
  const subagentGroups = useMemo(() => {
    const groups = new Map<string, DelegatedTask[]>();
    for (const task of subagents) {
      const key = task.parentRunId;
      const group = groups.get(key);
      if (group) group.push(task);
      else groups.set(key, [task]);
    }
    return [...groups.entries()]
      .map(([parentRunId, tasks]) => {
        const sorted = [...tasks].sort((a, b) => a.startedAt - b.startedAt);
        const active = sorted.some((task) => isTaskActive(task.status));
        return {
          parentRunId,
          tasks: sorted,
          active,
          startedAt: sorted[0].startedAt,
          // A running child lives at the bottom of the current run, so later
          // answers cannot hide it. Finished children settle where they were.
          anchorTs: active
            ? Number.POSITIVE_INFINITY
            : Math.max(...sorted.map((task) => task.finishedAt ?? task.startedAt)),
        };
      })
      .sort((a, b) => a.anchorTs - b.anchorTs);
  }, [subagents]);
  const nativeGroups = useMemo(
    () => collectNativeSubagents(entries.map((entry) => entry.item)),
    [entries],
  );
  const nativeGroupByKey = useMemo(
    () => new Map(nativeGroups.map((group) => [group.key, group])),
    [nativeGroups],
  );
  const runIndexById = useMemo(() => new Map((runs ?? []).map((run) => [run.id, run.idx])), [runs]);
  const runStartedAtById = useMemo(
    () => new Map((runs ?? []).map((run) => [run.id, run.startedAt])),
    [runs],
  );
  // Tick hairline: an error or an edit is worth seeing before jumping there.
  const tickKindByRun = useMemo(() => {
    const kinds = new Map<string, HistoryTick["kind"]>();
    for (const run of runs ?? []) {
      const runView = views[run.id];
      const failed =
        Boolean(runView?.error) || runView?.stopReason === "failed" || run.status === "failed";
      const edited = runView !== undefined && viewHasEditTool(runView);
      kinds.set(run.id, failed ? "error" : edited ? "edit" : "user");
    }
    return kinds;
  }, [runs, views]);
  useEffect(() => {
    if (threadId) void useSubagentsStore.getState().load(threadId);
  }, [threadId]);
  // Checkpoints arrive with the run and stay valid for finished turns.
  const prevRunStatusRef = useRef<Record<string, RunStatus | undefined>>({});
  useEffect(() => {
    if (!threadId) return;
    const status = activeRun?.status;
    const prevStatus = prevRunStatusRef.current[threadId];
    prevRunStatusRef.current[threadId] = status;
    const finished =
      (prevStatus === "running" || prevStatus === "queued") &&
      status !== undefined &&
      status !== "running" &&
      status !== "queued";
    if (finished) {
      void useGitStore.getState().loadCheckpoints?.(threadId, { force: true });
    } else if (!useGitStore.getState().byThread[threadId]?.checkpointsLoaded) {
      void useGitStore.getState().loadCheckpoints?.(threadId);
    }
  }, [threadId, activeRun?.status]);
  const hasView = view !== undefined;
  const hasContent =
    pendingUser !== undefined ||
    entries.length > 0 ||
    subagents.length > 0 ||
    nativeGroups.length > 0 ||
    (view?.plan?.length ?? 0) > 0 ||
    view?.pendingApproval !== undefined ||
    view?.error !== undefined;
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  // Find-in-thread searches only the rendered transcript content.
  const [searchOpen, setSearchOpen] = useState(false);
  // Windowing (§6.5): a 10k-event thread must scroll at 60 fps — render the
  // tail window only, expandable in chunks ("Earlier messages").
  const [windowSize, setWindowSize] = useState(TRANSCRIPT_WINDOW);
  const [activeHistoryKey, setActiveHistoryKey] = useState<string | null>(null);
  const [showScrollToEnd, setShowScrollToEnd] = useState(false);
  const followStreaming = useSettingsStore((s) => s.followStreaming);
  const checkpoints =
    useGitStore((s) => (threadId ? s.byThread[threadId]?.checkpoints : undefined)) ?? [];
  const restoringCheckpoint =
    useGitStore((s) => (threadId ? s.byThread[threadId]?.restoringCheckpoint : undefined)) ?? null;
  // Follow the stream only while the reader is already at the bottom.
  const isAtBottomRef = useRef(true);
  // Opening-pin observer: released on real input or once the reader scrolls up.
  const openingPinReleaseRef = useRef<(() => void) | null>(null);
  // One pending pin frame at a time: repeated deltas must not queue up and
  // fight the reader's wheel.
  const pinFrameRef = useRef(0);
  const pinToBottom = useCallback(() => {
    if (pinFrameRef.current) return;
    pinFrameRef.current = requestAnimationFrame(() => {
      pinFrameRef.current = 0;
      // The reader may have scrolled up while the frame was pending.
      if (!isAtBottomRef.current) return;
      const container = scrollRef.current;
      // scrollHeight includes the pb-7 gap, so the composer gap stays constant.
      if (container) container.scrollTop = container.scrollHeight;
    });
  }, []);
  useEffect(() => () => cancelAnimationFrame(pinFrameRef.current), []);
  // Long user bubbles cap at half the visible transcript height.
  const [viewportHeight, setViewportHeight] = useState(0);
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const update = () => setViewportHeight(el.clientHeight);
    update();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(update);
    observer.observe(el);
    return () => observer.disconnect();
  }, [hasView, hasContent, threadId]);
  const clampMaxPx = computeUserClampHeight(viewportHeight);

  // Reset the window when switching threads, not when a new run starts: the
  // merged transcript of the same thread must keep its expanded window.
  useEffect(() => {
    setWindowSize(TRANSCRIPT_WINDOW);
    setActiveHistoryKey(null);
    setShowScrollToEnd(false);
    setSearchOpen(false);
    isAtBottomRef.current = true;
  }, [threadId]);

  // Opening a thread lands on the newest message. Runs in the layout pass,
  // before paint: the first layout fires its own scroll event from 0, which
  // cleared the at-bottom flag before a deferred pin could run.
  useLayoutEffect(() => {
    if (!threadId || !hasView || !hasContent) return;
    const container = scrollRef.current;
    if (!container) return;
    container.scrollTop = container.scrollHeight;
    isAtBottomRef.current = true;
    setShowScrollToEnd(false);
    // Tables, code blocks and images settle a frame or two later; keep the
    // opening position at the bottom until the reader takes over. A wheel, a
    // press or a key is explicit intent and releases the pin; the 160px gate
    // covers the scroll handler that already cleared the at-bottom flag
    // against the taller content.
    const content = contentRef.current;
    if (!content || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      const distance = container.scrollHeight - container.scrollTop - container.clientHeight;
      if (distance > 160) return;
      container.scrollTop = container.scrollHeight;
      isAtBottomRef.current = true;
      setShowScrollToEnd(false);
    });
    observer.observe(content);
    const events = ["wheel", "pointerdown", "touchstart", "keydown"] as const;
    const release = () => {
      observer.disconnect();
      for (const name of events) container.removeEventListener(name, release);
      if (openingPinReleaseRef.current === release) openingPinReleaseRef.current = null;
    };
    for (const name of events) container.addEventListener(name, release, { passive: true });
    openingPinReleaseRef.current = release;
    return release;
  }, [threadId, hasView, hasContent]);

  // Mod+F opens find-in-thread; the bar owns Enter/Escape once it is focused.
  useEffect(() => {
    if (!threadId) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (!matchesBinding(event, "Mod+f")) return;
      event.preventDefault();
      setSearchOpen(true);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [threadId]);

  // Follow the stream: pin only while the reader is at the bottom.
  useEffect(() => {
    if (!followStreaming || !isAtBottomRef.current) return;
    pinToBottom();
  }, [view, followStreaming, pinToBottom]);

  // Markdown's trailing throttle can grow the DOM between events; keep the
  // view pinned when the reader has not scrolled away.
  useEffect(() => {
    const content = scrollRef.current?.firstElementChild;
    if (!content || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (!followStreaming || !isAtBottomRef.current) return;
      pinToBottom();
    });
    observer.observe(content);
    return () => observer.disconnect();
  }, [threadId, hasView, entries.length, followStreaming, pinToBottom]);

  // The composer changes the transcript height. Keep a pinned reader pinned;
  // a reader who scrolled up only gets the "Scroll to end" pill refreshed.
  useEffect(() => {
    const container = scrollRef.current;
    if (!container || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (isAtBottomRef.current) {
        pinToBottom();
      } else {
        const atBottom = container.scrollHeight - container.scrollTop - container.clientHeight < 48;
        setShowScrollToEnd(!atBottom);
      }
    });
    observer.observe(container);
    return () => observer.disconnect();
  }, [hasView, hasContent, threadId, pinToBottom]);

  if (!threadId) return <EmptyState />;

  if (!view) {
    if (!pendingUser && subagentGroups.length === 0) return <EmptyState />;
    return (
      <div className="relative flex min-h-0 flex-1">
        <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
          <div className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-6 pt-6 pb-7">
            {pendingUser && (
              <UserRow
                text={pendingUser.text}
                images={pendingUser.images}
                ts={pendingUser.ts}
                clampMaxPx={clampMaxPx}
              />
            )}
            {pendingUser && <ThinkingRow />}
            {subagentGroups.map((group) =>
              group.tasks.length > 1 ? (
                <SubagentGroupCard key={group.parentRunId} tasks={group.tasks} />
              ) : (
                <SubagentCard key={group.tasks[0].taskId} task={group.tasks[0]} />
              ),
            )}
          </div>
        </div>
      </div>
    );
  }

  if (!hasContent && !view.streaming) return <EmptyState />;

  const crashed = view.error !== undefined || view.stopReason === "failed";
  // Recovery (§8 M7): a protocol/agent failure offers to re-send the turn.
  const retryItem = [...view.items].reverse().find((item) => item.type === "user");
  const hiddenCount = Math.max(entries.length - windowSize, 0);
  const windowedEntries = entries.slice(hiddenCount);
  const historyTicks: HistoryTick[] = [];
  entries.forEach((entry, globalIndex) => {
    if (entry.item.type === "user") {
      historyTicks.push({
        key: entry.key,
        label: entry.item.text.trim().slice(0, 80) || t("chat.imagePrompt"),
        globalIndex,
        kind: tickKindByRun.get(entry.runId) ?? "user",
      });
    }
  });

  const jumpToTick = (tick: HistoryTick) => {
    if (tick.globalIndex < hiddenCount) {
      setWindowSize((size) => Math.max(size, entries.length - tick.globalIndex + 20));
    }
    // After the expansion renders, scroll the newly mounted row into view.
    requestAnimationFrame(() => {
      scrollRef.current
        ?.querySelector(`[data-history-key="${tick.key}"]`)
        ?.scrollIntoView({ block: "start", behavior: "smooth" });
    });
  };

  // Active tick = topmost user row still visible; also track bottom pinning.
  const trackActiveTick = () => {
    const container = scrollRef.current;
    if (!container) return;
    isAtBottomRef.current =
      container.scrollHeight - container.scrollTop - container.clientHeight < 48;
    // A scrollbar drag or a tick jump never fires wheel/pointerdown on the
    // container; leaving the bottom is intent enough to drop the opening pin.
    if (!isAtBottomRef.current) openingPinReleaseRef.current?.();
    setShowScrollToEnd(!isAtBottomRef.current);
    const top = container.getBoundingClientRect().top;
    let current: string | null = null;
    for (const row of container.querySelectorAll<HTMLElement>("[data-history-user]")) {
      if (row.getBoundingClientRect().bottom > top) {
        current = row.dataset.historyKey ?? null;
        break;
      }
    }
    setActiveHistoryKey((previous) => (previous === current ? previous : current));
  };

  return (
    <div className="relative flex min-h-0 flex-1">
      <div
        ref={scrollRef}
        data-chat-scroll
        onScroll={trackActiveTick}
        className="flex min-h-0 flex-1 flex-col overflow-y-auto"
      >
        <div
          ref={contentRef}
          className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-6 pt-6 pb-7"
        >
          {hiddenCount > 0 && (
            <button
              onClick={() => setWindowSize((n) => n + TRANSCRIPT_WINDOW)}
              className="mx-auto rounded-(--radius-sm) border border-border-subtle px-3 py-1 text-xs text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
            >
              {t("chat.earlierMessagesHidden", { count: hiddenCount })}
            </button>
          )}
          {windowedEntries.length > 0 && (
            <TimelineRows
              threadId={threadId}
              entries={windowedEntries}
              allEntries={entries}
              hiddenCount={hiddenCount}
              subagentGroups={subagentGroups}
              nativeGroupByKey={nativeGroupByKey}
              runIndexById={runIndexById}
              runStartedAtById={runStartedAtById}
              clampMaxPx={clampMaxPx}
              activeRunId={activeRun?.id}
              streaming={view.streaming}
              checkpoints={checkpoints}
              restoringCheckpoint={restoringCheckpoint}
            />
          )}

          {pendingUser && (
            <div>
              <UserRow
                text={pendingUser.text}
                images={pendingUser.images}
                ts={pendingUser.ts}
                clampMaxPx={clampMaxPx}
              />
            </div>
          )}

          {pendingUser && !view.streaming && <ThinkingRow />}

          {view.streaming && activeRun?.startedAt !== undefined && (
            <WorkingTimer startedAt={activeRun.startedAt} />
          )}

          {entries.length === 0 && view.streaming && activeRun?.startedAt === undefined && (
            <div className="flex items-center gap-2 py-1 text-sm text-text-tertiary">
              <ThinkingAscii />
              <span className="activity-shimmer">{t("chat.workingEllipsis")}</span>
            </div>
          )}

          {view.plan && view.plan.length > 0 && <PlanCard entries={view.plan} />}

          {view.pendingApproval && runId && (
            <ApprovalCard runId={runId} approval={view.pendingApproval} />
          )}

          {crashed && (
            <CrashBanner
              detail={view.error ?? t("chat.failureNoReason")}
              retryText={retryItem?.text}
              onRetry={
                threadId && retryItem
                  ? () => void retryLastMessage(threadId, runId, retryItem.text, retryItem.images)
                  : undefined
              }
            />
          )}

          {!view.streaming && view.stopReason && view.stopReason !== "end_turn" && (
            <FinishDivider stopReason={view.stopReason} />
          )}
        </div>
      </div>
      {searchOpen && (
        <ThreadSearchBar containerRef={contentRef} onClose={() => setSearchOpen(false)} />
      )}
      {showScrollToEnd && (
        <button
          type="button"
          aria-label={t("chat.scrollToEnd")}
          onClick={() => {
            isAtBottomRef.current = true;
            setShowScrollToEnd(false);
            const container = scrollRef.current;
            if (container) container.scrollTop = container.scrollHeight;
          }}
          className="absolute bottom-4 left-1/2 z-30 flex h-8 -translate-x-1/2 items-center gap-1.5 rounded-full border border-border-strong bg-surface-raised/95 px-3 text-xs text-text-secondary shadow-(--shadow-composer) transition hover:bg-surface-raised hover:text-text-primary"
        >
          <ChevronDown size={13} /> {t("chat.scrollToEnd")}
        </button>
      )}
      <HistoryTicks ticks={historyTicks} activeKey={activeHistoryKey} onJump={jumpToTick} />
    </div>
  );
}

const ChatItemRow = memo(
  function ChatItemRow({
    item,
    clampMaxPx,
    runStartedAt,
  }: {
    item: ChatItem;
    clampMaxPx: number;
    runStartedAt?: number;
  }) {
    switch (item.type) {
      case "user":
        return (
          <UserRow text={item.text} images={item.images} ts={item.ts} clampMaxPx={clampMaxPx} />
        );
      case "assistant":
        return (
          <TextRow
            text={item.text}
            streaming={item.streaming}
            ts={item.ts}
            runStartedAt={runStartedAt}
          />
        );
      case "trace":
        return <TraceRow optionId={item.optionId} />;
      case "compaction":
        return <CompactionDivider item={item} />;
      case "notice":
        return <NoticeRow level={item.level} message={item.message} />;
    }
  },
  (prev, next) =>
    prev.item === next.item &&
    prev.clampMaxPx === next.clampMaxPx &&
    prev.runStartedAt === next.runStartedAt,
);

type TimelineEntry = TimelineRow;

/** T3-style brake/ASCII spinner shown while the agent is working. */
export function ThinkingAscii() {
  const frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
  const [frame, setFrame] = useState(0);
  useEffect(() => {
    if (
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
    ) {
      return;
    }
    const timer = window.setInterval(() => setFrame((value) => (value + 1) % frames.length), 90);
    return () => window.clearInterval(timer);
  }, [frames.length]);
  return (
    <span aria-hidden data-search-ignore className="inline-block w-3 shrink-0 text-accent">
      {frames[frame]}
    </span>
  );
}

function isZeroSecondThought(item: ChatItem): boolean {
  return (
    item.type === "thought" &&
    !item.streaming &&
    (item.text.trim().length === 0 ||
      Math.floor(Math.max(0, item.endedAt - item.startedAt) / 1000) === 0)
  );
}

function isActionItem(item: ChatItem): boolean {
  return item.type === "tool" || item.type === "thought" || item.type === "trace";
}

/** Reads and searches are exploration; quiet mode folds them away. */
function isExploreTool(item: ChatItem): boolean {
  if (item.type !== "tool") return false;
  const kind = normalizeToolKind(item);
  return kind === "read" || kind === "search";
}

function summarizeActionGroup(items: ChatItem[]): string {
  let files = 0;
  let commands = 0;
  let reads = 0;
  let searches = 0;
  let other = 0;
  let thoughts = 0;
  for (const item of items) {
    if (item.type === "thought") {
      thoughts += 1;
      continue;
    }
    if (item.type !== "tool") continue;
    switch (normalizeToolKind(item)) {
      case "edit":
      case "delete":
      case "move":
        files += 1;
        break;
      case "execute":
        commands += 1;
        break;
      case "read":
        reads += 1;
        break;
      case "search":
        searches += 1;
        break;
      default:
        other += 1;
    }
  }
  const parts: string[] = [];
  if (commands > 0) parts.push(plural("chat.tool.ranCommands", commands));
  if (files > 0) parts.push(plural("chat.tool.changedFiles", files));
  if (reads > 0) parts.push(plural("chat.tool.readFiles", reads));
  if (searches > 0) parts.push(plural("chat.tool.searchedTimes", searches));
  if (other > 0) parts.push(plural("chat.tool.otherActions", other));
  if (parts.length === 0) {
    return thoughts > 0
      ? plural("chat.tool.thoughtTimes", thoughts)
      : translate("chat.tool.actions");
  }
  const summary =
    parts.length === 1
      ? parts[0]
      : `${parts.slice(0, -1).join(", ")} ${translate("chat.list.and")} ${parts[parts.length - 1]}`;
  return summary.charAt(0).toUpperCase() + summary.slice(1);
}

type SubagentAnchor = {
  parentRunId: string;
  tasks: DelegatedTask[];
  active: boolean;
  startedAt: number;
  anchorTs: number;
};

type NativeGroup = ReturnType<typeof collectNativeSubagents>[number];

function entryTimestamp(entry: TimelineEntry): number | undefined {
  return entry.item.type === "thought" ? entry.item.startedAt : entry.item.ts;
}

/** Messages keep their order; each run's action row renders after its last message. */
function TimelineRows({
  threadId,
  entries,
  allEntries,
  hiddenCount,
  subagentGroups,
  nativeGroupByKey,
  runIndexById,
  runStartedAtById,
  clampMaxPx,
  activeRunId,
  streaming,
  checkpoints,
  restoringCheckpoint,
}: {
  threadId: string;
  entries: TimelineEntry[];
  allEntries: TimelineEntry[];
  hiddenCount: number;
  subagentGroups: SubagentAnchor[];
  nativeGroupByKey: Map<string, NativeGroup>;
  runIndexById: Map<string, number>;
  runStartedAtById: Map<string, number>;
  clampMaxPx: number;
  activeRunId?: string;
  streaming?: boolean;
  checkpoints: string[];
  restoringCheckpoint: string | null;
}) {
  const rows: ReactNode[] = [];
  const renderedNative = new Set<string>();

  const segments: Array<{ runId: string; entries: TimelineEntry[] }> = [];
  for (const entry of entries) {
    const last = segments[segments.length - 1];
    if (last && last.runId === entry.runId) last.entries.push(entry);
    else segments.push({ runId: entry.runId, entries: [entry] });
  }

  const visibleRuns = new Set(segments.map((segment) => segment.runId));
  const allRuns = new Set(allEntries.map((entry) => entry.runId));
  const firstVisibleIdx = segments.length
    ? (runIndexById.get(segments[0].runId) ?? -Infinity)
    : Infinity;
  const pushGroup = (group: SubagentAnchor) => {
    rows.push(
      group.tasks.length > 1 ? (
        <SubagentGroupCard key={`subagent-${group.parentRunId}`} tasks={group.tasks} />
      ) : (
        <SubagentCard key={group.tasks[0].taskId} task={group.tasks[0]} />
      ),
    );
  };

  const groupsForRun = new Map<string, SubagentAnchor[]>();
  const floating: Array<{ beforeIndex: number; group: SubagentAnchor }> = [];
  // A group with a running task always sits at the bottom of the transcript,
  // right above the live action row — its parent run may be far above.
  const activeGroups: SubagentAnchor[] = [];
  for (const group of subagentGroups) {
    if (group.active) {
      activeGroups.push(group);
      continue;
    }
    if (visibleRuns.has(group.parentRunId)) {
      const list = groupsForRun.get(group.parentRunId) ?? [];
      list.push(group);
      groupsForRun.set(group.parentRunId, list);
      continue;
    }
    // Its run is above the visible window: reveal it with "Earlier messages".
    if (allRuns.has(group.parentRunId)) continue;
    const runIdx = runIndexById.get(group.parentRunId);
    if (runIdx === undefined) {
      floating.push({ beforeIndex: segments.length, group });
      continue;
    }
    if (hiddenCount > 0 && runIdx < firstVisibleIdx) continue;
    const beforeIndex = segments.findIndex(
      (segment) => (runIndexById.get(segment.runId) ?? Infinity) > runIdx,
    );
    floating.push({ beforeIndex: beforeIndex === -1 ? segments.length : beforeIndex, group });
  }
  activeGroups.sort((a, b) => a.startedAt - b.startedAt);
  let activePushed = false;
  const pushActiveGroups = () => {
    for (const group of activeGroups) pushGroup(group);
    activePushed = true;
  };

  segments.forEach((segment, segmentIndex) => {
    for (const item of floating) {
      if (item.beforeIndex === segmentIndex) pushGroup(item.group);
    }
    const actions: TimelineEntry[] = [];
    const anchors = groupsForRun.get(segment.runId) ?? [];
    let anchorIndex = 0;
    const flushAnchorsBefore = (ts: number | undefined) => {
      while (
        anchorIndex < anchors.length &&
        (ts === undefined || anchors[anchorIndex].anchorTs < ts)
      ) {
        pushGroup(anchors[anchorIndex]);
        anchorIndex += 1;
      }
    };

    for (const entry of segment.entries) {
      if (isZeroSecondThought(entry.item)) continue;
      if (isNativeSubagentItem(entry.item)) {
        const key =
          entry.item.type === "tool" ? nativeSubagentInfo(entry.item)?.parentToolUseId : undefined;
        if (key && !renderedNative.has(key)) {
          renderedNative.add(key);
          const group = nativeGroupByKey.get(key);
          if (group) {
            flushAnchorsBefore(entryTimestamp(entry));
            rows.push(
              <div key={`native-${key}`} data-history-key={entry.key}>
                <NativeSubagentCard group={group} />
              </div>,
            );
          }
        }
        continue;
      }
      if (isActionItem(entry.item)) {
        actions.push(entry);
        continue;
      }
      flushAnchorsBefore(entryTimestamp(entry));
      rows.push(
        <div
          key={entry.key}
          data-history-key={entry.key}
          data-history-user={entry.item.type === "user" ? entry.key : undefined}
        >
          <ChatItemRow
            item={entry.item}
            clampMaxPx={clampMaxPx}
            runStartedAt={runStartedAtById.get(entry.runId)}
          />
        </div>,
      );
    }
    while (anchorIndex < anchors.length) {
      pushGroup(anchors[anchorIndex]);
      anchorIndex += 1;
    }
    if (actions.length > 0) {
      // Running subagents sit directly above the live action row.
      if (!activePushed && streaming === true && segment.runId === activeRunId) {
        pushActiveGroups();
      }
      // One smart row per run, after all of that run's messages: tools,
      // thoughts and traces stay together and never split the reply.
      rows.push(
        <div key={`action-group-${segment.runId}`} data-history-key={actions[0].key}>
          <ActionGroupRow
            entries={actions}
            streaming={streaming === true && segment.runId === activeRunId}
            threadId={threadId}
          />
        </div>,
      );
    }
    // A finished turn with a checkpoint can be reviewed or undone in place.
    const finished = segment.runId !== activeRunId || streaming !== true;
    if (finished && checkpoints.includes(segment.runId)) {
      rows.push(
        <RunActions
          key={`run-actions-${segment.runId}`}
          threadId={threadId}
          runId={segment.runId}
          restoring={restoringCheckpoint === segment.runId}
        />,
      );
    }
  });

  for (const item of floating) {
    if (item.beforeIndex >= segments.length) pushGroup(item.group);
  }
  if (!activePushed) pushActiveGroups();
  return <>{rows}</>;
}

/**
 * Turn-level actions for a finished run: review its diff, or restore the
 * workspace to that checkpoint with an inline two-step confirmation.
 */
function RunActions({
  threadId,
  runId,
  restoring,
}: {
  threadId: string;
  runId: string;
  restoring: boolean;
}) {
  const t = useT();
  const [armed, setArmed] = useState(false);
  const [restored, setRestored] = useState(false);
  // Safety checkpoint of the files this rollback replaced; drives Undo.
  const [backupId, setBackupId] = useState<string | null>(null);

  useEffect(() => {
    if (!restored) return;
    const timer = window.setTimeout(() => {
      setRestored(false);
      setBackupId(null);
    }, 8000);
    return () => window.clearTimeout(timer);
  }, [restored]);

  useEffect(() => {
    if (!armed) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      setArmed(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [armed]);

  const openDiff = () => {
    void useGitStore.getState().viewCheckpointDiff?.(threadId, runId);
    useUiStore.getState().setRightPanelTab("diff");
  };

  const confirmRollback = () => {
    setArmed(false);
    void (async () => {
      const ok = await useGitStore.getState().restoreCheckpoint?.(threadId, runId);
      if (ok) {
        setRestored(true);
        setBackupId(useGitStore.getState().byThread[threadId]?.restoreBackupId ?? null);
      }
    })();
  };

  const undoRollback = () => {
    void (async () => {
      const ok = await useGitStore.getState().undoRestore?.(threadId);
      if (ok) {
        setBackupId(null);
        setRestored(false);
      }
    })();
  };

  return (
    <div className="group flex min-h-6 flex-wrap items-center gap-3 py-0.5 text-xs text-text-tertiary">
      {restoring ? (
        <span className="activity-shimmer">{t("chat.turn.rollingBack")}</span>
      ) : armed ? (
        <>
          <span className="text-text-secondary">{t("chat.turn.rollbackConfirmDirty")}</span>
          <button
            type="button"
            onClick={confirmRollback}
            className="text-text-secondary transition hover:text-text-primary"
          >
            {t("common.yes")}
          </button>
          <button
            type="button"
            onClick={() => setArmed(false)}
            className="text-text-tertiary transition hover:text-text-primary"
          >
            {t("common.cancel")}
          </button>
        </>
      ) : (
        <span className="flex items-center gap-3 opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100">
          <button
            type="button"
            onClick={openDiff}
            className="text-text-tertiary transition hover:text-text-primary"
          >
            {t("chat.turn.diff")}
          </button>
          <button
            type="button"
            onClick={() => setArmed(true)}
            className="text-text-tertiary transition hover:text-text-primary"
          >
            {t("chat.turn.rollback")}
          </button>
        </span>
      )}
      {restored && (
        <span className="flex items-center gap-2 text-success">
          {t("chat.turn.restored")}
          {backupId && (
            <button
              type="button"
              onClick={undoRollback}
              className="text-text-tertiary underline-offset-2 transition hover:text-text-primary hover:underline"
            >
              {t("chat.turn.undo")}
            </button>
          )}
        </span>
      )}
    </div>
  );
}

/** One tool payload cannot monopolize the DOM; the Raw toggle shows the rest. */
const MAX_DETAIL_CHARS = 12_000;

const clipDetail = (text: string): string =>
  text.length > MAX_DETAIL_CHARS ? `${text.slice(0, MAX_DETAIL_CHARS)}\n…` : text;

function ActionGroupRow({
  entries,
  streaming,
  threadId,
}: {
  entries: TimelineEntry[];
  streaming?: boolean;
  threadId: string;
}) {
  const t = useT();
  const items = entries.map((entry) => entry.item);
  const last = items[items.length - 1];
  const activeItem = [...items]
    .reverse()
    .find(
      (item) =>
        (item.type === "tool" && (item.status === "pending" || item.status === "in_progress")) ||
        (item.type === "thought" && item.streaming),
    );
  const active = activeItem !== undefined;
  // The run-level spinner and clock live in WorkingTimer; this row spins only
  // while one of its own items is live.
  const spinning = active;
  // A manual open survives individual completions and folds only with the run.
  const runActive = Boolean(streaming) || active;
  const verbosity = useSettingsStore((s) => s.transcriptVerbosity);
  const quiet = verbosity === "quiet";
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (!runActive) setOpen(false);
  }, [runActive]);
  const allExplore = items.length > 0 && items.every(isExploreTool);
  let label: string;
  if (activeItem?.type === "thought") {
    label = thoughtPreview(activeItem.text) ?? t("chat.thinking");
  } else if (activeItem?.type === "tool") {
    label = deriveToolTitle(activeItem, "present");
  } else if (quiet && !runActive && allExplore) {
    label = plural("chat.quietSummary", items.length);
  } else if (items.length === 1 && last.type === "thought") {
    label = thoughtPreview(last.text) ?? summarizeActionGroup(items);
  } else if (items.length === 1 && last.type === "trace") {
    label = t("chat.trace.autoAllowed", { optionId: last.optionId });
  } else {
    label = summarizeActionGroup(items);
  }

  const SingleIcon =
    last.type === "tool"
      ? toolIcon(normalizeToolKind(last))
      : last.type === "thought"
        ? Brain
        : ShieldCheck;
  const Icon = items.length > 1 ? Eye : SingleIcon;

  return (
    <div>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex w-full items-center gap-2 py-0.5 text-left"
      >
        {spinning ? <ThinkingAscii /> : <Icon size={13} className="shrink-0 text-text-secondary" />}
        <span
          className={`min-w-0 flex-1 truncate text-sm ${
            spinning ? "activity-shimmer" : "text-text-secondary"
          }`}
        >
          {label}
        </span>
        <ChevronRight
          size={12}
          className={`shrink-0 text-text-tertiary transition-transform ${open ? "rotate-90" : ""}`}
        />
      </button>
      {open && (
        <div className="space-y-2 py-1 pl-5">
          {quiet
            ? quietActionRows(entries, threadId)
            : entries.map((entry) => actionDetailRow(entry, threadId))}
        </div>
      )}
    </div>
  );
}

function actionDetailRow(entry: TimelineEntry, threadId: string): ReactNode {
  return entry.item.type === "tool" ? (
    <ActionDetail key={entry.key} item={entry.item} threadId={threadId} />
  ) : entry.item.type === "thought" ? (
    <ThoughtDetail key={entry.key} item={entry.item} />
  ) : entry.item.type === "trace" ? (
    <TraceRow key={entry.key} optionId={entry.item.optionId} />
  ) : null;
}

/**
 * Quiet transcript: consecutive reads/searches collapse into one compact
 * sub-row; edits, commands, thoughts and traces stay directly visible.
 */
function quietActionRows(entries: TimelineEntry[], threadId: string): ReactNode[] {
  const rows: ReactNode[] = [];
  for (let index = 0; index < entries.length; index += 1) {
    const entry = entries[index];
    if (!isExploreTool(entry.item)) {
      rows.push(actionDetailRow(entry, threadId));
      continue;
    }
    let end = index + 1;
    while (end < entries.length && isExploreTool(entries[end].item)) end += 1;
    const group = entries.slice(index, end);
    if (group.length > 1)
      rows.push(<QuietExploreGroup key={group[0].key} entries={group} threadId={threadId} />);
    else rows.push(actionDetailRow(entry, threadId));
    index = end - 1;
  }
  return rows;
}

function QuietExploreGroup({ entries, threadId }: { entries: TimelineEntry[]; threadId: string }) {
  const [open, setOpen] = useState(false);
  let reads = 0;
  for (const entry of entries) {
    if (entry.item.type === "tool" && normalizeToolKind(entry.item) === "read") reads += 1;
  }
  const searches = entries.length - reads;
  const parts: string[] = [];
  if (reads > 0) parts.push(plural("chat.quietSummary.read", reads));
  if (searches > 0) parts.push(plural("chat.quietSummary.search", searches));
  return (
    <div>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="flex min-h-6 w-full items-center gap-1.5 text-left text-xs text-text-tertiary"
      >
        <ChevronRight
          size={12}
          className={`shrink-0 text-text-tertiary transition-transform ${open ? "rotate-90" : ""}`}
        />
        <span className="min-w-0 flex-1 truncate">{parts.join(" · ")}</span>
      </button>
      {open && (
        <div className="space-y-2 py-1 pl-5">
          {entries.map((entry) => actionDetailRow(entry, threadId))}
        </div>
      )}
    </div>
  );
}

function ThoughtDetail({ item }: { item: ThoughtChatItem }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const hasText = item.text.trim().length > 0;
  const preview = thoughtPreview(item.text);
  const duration = formatDuration(item.startedAt, item.endedAt);
  const label = preview
    ? t("chat.thoughtPreviewWithDuration", { preview, duration })
    : t("chat.thoughtFor", { duration });
  return (
    <div className="py-0.5">
      {hasText ? (
        <button
          type="button"
          onClick={() => setExpanded((value) => !value)}
          aria-expanded={expanded}
          className="flex w-full items-center gap-1.5 text-left text-xs text-text-tertiary"
        >
          <ChevronRight
            size={11}
            className={`shrink-0 transition-transform ${expanded ? "rotate-90" : ""}`}
          />
          <Brain size={11} className="shrink-0" />
          {label}
        </button>
      ) : (
        <div className="flex items-center gap-1.5 text-xs text-text-tertiary">
          <Brain size={11} className="shrink-0" />
          {label}
        </div>
      )}
      {hasText && expanded && (
        <p className="mt-0.5 pl-4 text-sm whitespace-pre-wrap text-text-tertiary italic">
          {item.text}
        </p>
      )}
    </div>
  );
}

const DIFF_KINDS = new Set(["edit", "write", "move", "delete"]);

const ActionDetail = memo(function ActionDetail({
  item,
  threadId,
}: {
  item: ToolChatItem;
  threadId: string;
}) {
  const t = useT();
  const [raw, setRaw] = useState(false);
  const kind = normalizeToolKind(item);
  const Icon = toolIcon(kind);
  const path = toolPath(item);
  const range = toolLineRange(item);
  const output = clipDetail(toolOutputText(item));
  const image = findImageCandidate(item.rawOutput ?? item.content ?? item.rawInput);
  const excerpt = kind === "read" && output ? numberedExcerpt(output, range?.start ?? 1) : null;
  const canDiff = DIFF_KINDS.has(kind) && path !== null;
  const title = deriveToolTitle(
    item,
    item.status === "in_progress" || item.status === "pending" ? "present" : "past",
  );
  const command = kind === "execute" ? toolCommand(item) : null;
  const query = kind === "search" ? toolQuery(item) : null;
  const hasRaw =
    item.rawInput !== undefined || item.rawOutput !== undefined || item.content !== undefined;
  const hasDetails = Boolean(
    (command && command !== title) ||
    (query && query !== title) ||
    excerpt ||
    output ||
    image ||
    hasRaw,
  );
  const [expanded, setExpanded] = useState(false);

  return (
    <div className="py-0.5">
      <div className="flex items-center gap-1.5 text-sm text-text-secondary">
        {hasDetails ? (
          <button
            type="button"
            onClick={() => setExpanded((value) => !value)}
            aria-expanded={expanded}
            className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
          >
            <ChevronRight
              size={11}
              className={`shrink-0 text-text-tertiary transition-transform ${
                expanded ? "rotate-90" : ""
              }`}
            />
            <Icon size={12} className="shrink-0 text-text-tertiary" />
            <span className="min-w-0 truncate">{title}</span>
            {range && (
              <span className="shrink-0 text-xs text-text-tertiary">
                {range.start}–{range.end}
              </span>
            )}
          </button>
        ) : (
          <div className="flex min-w-0 flex-1 items-center gap-1.5">
            <Icon size={12} className="shrink-0 text-text-tertiary" />
            <span className="min-w-0 truncate">{title}</span>
            {range && (
              <span className="shrink-0 text-xs text-text-tertiary">
                {range.start}–{range.end}
              </span>
            )}
          </div>
        )}
        {item.status === "failed" && (
          <span data-status-dot="failed" className="h-1.5 w-1.5 shrink-0 rounded-full bg-danger" />
        )}
        {canDiff && (
          <button
            type="button"
            onClick={() => useUiStore.getState().setRightPanelTab("diff")}
            className="ml-auto shrink-0 rounded-(--radius-sm) border border-border-subtle px-1.5 py-0.5 text-xs text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
          >
            {t("chat.action.openDiff")}
          </button>
        )}
      </div>
      {hasDetails && expanded && (
        <div>
          {command && command !== title && (
            <pre className="mt-1 overflow-x-auto rounded-(--radius-sm) bg-code-bg px-2 py-1 font-mono text-xs text-text-secondary">
              $ {command}
            </pre>
          )}
          {query && query !== title && (
            <div className="mt-1 font-mono text-xs text-text-tertiary">{query}</div>
          )}
          {excerpt ? (
            <div className="mt-1 max-h-64 overflow-auto rounded-(--radius-sm) bg-code-bg py-1 font-mono text-xs">
              {excerpt.lines.map((line) => (
                <div key={line.n} className="flex px-2">
                  <span className="w-10 shrink-0 pr-2 text-right text-text-tertiary/70 select-none">
                    {line.n}
                  </span>
                  <span className="whitespace-pre text-text-secondary">{line.text}</span>
                </div>
              ))}
              {excerpt.truncated > 0 && (
                <div className="px-2 pl-12 text-text-tertiary">
                  {plural("chat.action.moreLines", excerpt.truncated)}
                </div>
              )}
            </div>
          ) : output ? (
            <pre className="mt-1 max-h-48 overflow-auto rounded-(--radius-sm) bg-code-bg px-2 py-1 font-mono text-xs whitespace-pre-wrap text-text-secondary">
              {output}
            </pre>
          ) : null}
          {image && (
            <div className="mt-1">
              <ToolImage candidate={image} threadId={threadId} />
            </div>
          )}
          {hasRaw && (
            <button
              type="button"
              onClick={() => setRaw((value) => !value)}
              aria-expanded={raw}
              className="mt-1 text-xs text-text-tertiary transition hover:text-text-secondary"
            >
              {t("chat.tool.raw")}
            </button>
          )}
          {raw && (
            <pre className="mt-1 overflow-x-auto font-mono text-xs whitespace-pre-wrap text-text-tertiary">
              {clipDetail(
                JSON.stringify(
                  { input: item.rawInput, output: item.rawOutput ?? item.content },
                  null,
                  2,
                ),
              )}
            </pre>
          )}
        </div>
      )}
    </div>
  );
});

/** Immediate optimistic state between send and the first run event. */
function ThinkingRow() {
  const t = useT();
  return (
    <div className="flex items-center gap-2 py-1 text-sm text-text-tertiary">
      <ThinkingAscii />
      <span className="activity-shimmer">{t("chat.thinking")}…</span>
    </div>
  );
}

/** Live elapsed-time line under a streaming run ("Working for 4s"). */
function WorkingTimer({ startedAt }: { startedAt: number }) {
  const t = useT();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);
  return (
    <div data-search-ignore className="flex items-center gap-2 py-1 text-sm text-text-tertiary">
      <ThinkingAscii />
      <span className="activity-shimmer">
        {t("chat.workingFor", { duration: formatDuration(startedAt, now) })}
      </span>
    </div>
  );
}

function EmptyState() {
  const t = useT();
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center">
      <div className="flex flex-col items-center gap-2 text-center">
        <div className="flex h-12 w-12 items-center justify-center rounded-(--radius-lg) border border-border-subtle bg-surface">
          <MessageSquare size={20} className="text-text-tertiary" />
        </div>
        <p className="text-lg text-text-secondary">{t("chat.empty.title")}</p>
        <p className="max-w-[42ch] text-sm text-text-tertiary">{t("chat.empty.body")}</p>
      </div>
    </div>
  );
}

function formatTime(ts: number | undefined): string | null {
  if (!ts) return null;
  const hour12 = useSettingsStore.getState().timeFormat === "12h";
  return formatClock(ts, undefined, hour12);
}

/** `46s`, `2m 5s`, `1h 3m` — how long after the run started this message landed. */
export function formatElapsed(startedAt: number, ts: number): string {
  const seconds = Math.max(0, Math.floor((ts - startedAt) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/** Hover row under a message: copy, branch into a new thread, timestamp. */
function MessageActions({
  text,
  ts,
  startedAt,
  align,
}: {
  text: string;
  ts?: number;
  startedAt?: number;
  align: "left" | "right";
}) {
  const [copied, setCopied] = useState(false);
  const t = useT();
  const showTimestamps = useSettingsStore((s) => s.showTimestamps);
  const timeFormat = useSettingsStore((s) => s.timeFormat);
  void timeFormat;
  const time = showTimestamps ? formatTime(ts) : null;
  const elapsed = time && startedAt !== undefined && ts ? formatElapsed(startedAt, ts) : null;
  const copy = () => {
    void navigator.clipboard
      .writeText(text)
      .then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1200);
      })
      .catch(() => undefined);
  };
  const branch = () => {
    const threads = useThreadsStore.getState();
    const thread = threads.threads.find((candidate) => candidate.id === threads.activeThreadId);
    if (!thread) return;
    void threads
      .createThread(thread.projectId ?? null, t("chat.branchTitle", { text: text.slice(0, 48) }), {
        workspace: thread.workspace,
        worktree: false,
      })
      .then((next) => {
        // The message text seeds the branch's draft; transcript history stays
        // in the source thread.
        useDraftsStore.getState().setDraft(next.id, text);
        useUiStore.getState().setComposerFocusThreadId(next.id);
        useUiStore.getState().setPendingThread(next.id);
      })
      .catch((err) =>
        useUiStore.getState().setGlobalError({ kind: "storage", message: localizeIpcError(err) }),
      );
  };
  return (
    <div
      className={`flex items-center gap-0.5 opacity-0 transition group-hover:opacity-100 group-focus-within:opacity-100 ${
        align === "right" ? "justify-end" : "justify-start"
      }`}
    >
      <button
        type="button"
        aria-label={t("chat.copyMessage")}
        title={t("chat.copy")}
        onClick={copy}
        className="flex h-6 w-6 items-center justify-center rounded-(--radius-sm) text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
      >
        {copied ? <Check size={12} /> : <Copy size={12} />}
      </button>
      <button
        type="button"
        aria-label={t("chat.branchFromMessage")}
        title={t("chat.branchFromMessage")}
        onClick={branch}
        className="flex h-6 w-6 items-center justify-center rounded-(--radius-sm) text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
      >
        <GitBranch size={12} />
      </button>
      {time && (
        <span className="px-1 text-xs text-text-tertiary tabular-nums">
          {time}
          {elapsed ? ` · ${elapsed}` : ""}
        </span>
      )}
    </div>
  );
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/** Image tokens (`name 12 KB`) stay links in the sent bubble. */
function renderUserText(
  text: string,
  images: TranscriptImage[],
  sources: Record<string, LoadedImage>,
): ReactNode {
  const imageTokens = images
    .filter((image) => image.name)
    .map((image) => ({ name: image.name!, image }));
  // Text files travel inlined; the block lets the token download its content.
  const fileTokens: { name: string; content: string }[] = [];
  const block = /(?:^|\n)Attached file: (.+?)( \(truncated\))?\n(`{3,})\n([\s\S]*?)\n\3(?=\n|$)/g;
  for (const match of text.matchAll(block)) {
    if (match[1]) fileTokens.push({ name: match[1], content: match[4] ?? "" });
  }
  const names = [
    ...imageTokens.map((token) => token.name),
    ...fileTokens.map((token) => token.name),
  ];
  if (names.length === 0) return text;
  const alternatives = names.map((name) => `${escapeRegExp(name)} \\d+(?:\\.\\d+)? (?:B|KB|MB)`);
  const pattern = new RegExp(`(${alternatives.join("|")})`, "g");
  return text.split(pattern).map((part, index) => {
    const image = imageTokens.find((token) =>
      new RegExp(`^${escapeRegExp(token.name)} \\d`).test(part),
    );
    if (image) {
      const source = userImageSource(image.image, sources);
      if (!source?.src) return part;
      return (
        <button
          key={`${part}-${index}`}
          type="button"
          className="inline cursor-pointer text-accent underline decoration-accent/40 underline-offset-2 transition hover:decoration-accent"
          onClick={() => useUiStore.getState().openImagePreview(source.src!, image.name)}
        >
          {part}
        </button>
      );
    }
    const file = fileTokens.find((token) =>
      new RegExp(`^${escapeRegExp(token.name)} \\d`).test(part),
    );
    if (!file) return part;
    const href = `data:text/plain;charset=utf-8,${encodeURIComponent(file.content)}`;
    return (
      <a
        key={`${part}-${index}`}
        href={href}
        download={file.name}
        className="inline text-accent underline decoration-accent/40 underline-offset-2 transition hover:decoration-accent"
      >
        {part}
      </a>
    );
  });
}

function UserRow({
  text,
  images,
  ts,
  clampMaxPx,
}: {
  text: string;
  images: TranscriptImage[];
  ts?: number;
  clampMaxPx: number;
}) {
  const t = useT();
  const bodyId = useId();
  const bubbleRef = useRef<HTMLDivElement>(null);
  const textBodyRef = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const [overflowing, setOverflowing] = useState(false);
  const { sources, hostRef } = useUserImageSources(images);

  useLayoutEffect(() => {
    const el = textBodyRef.current;
    if (!el) return;
    const measure = () => setOverflowing(el.scrollHeight > clampMaxPx + 8);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [clampMaxPx, text]);

  const toggle = () => {
    const bubble = bubbleRef.current;
    const scroller = bubble?.closest<HTMLElement>("[data-chat-scroll]") ?? null;
    const topBefore = bubble && scroller ? bubble.getBoundingClientRect().top : 0;
    setExpanded((value) => !value);
    if (!bubble || !scroller) return;
    // Collapsing must not jump the reader: keep the bubble's top where it was.
    requestAnimationFrame(() => {
      const delta = bubble.getBoundingClientRect().top - topBefore;
      if (Math.abs(delta) > 1) scroller.scrollTop += delta;
    });
  };

  const clamped = overflowing && !expanded;

  return (
    <div ref={hostRef} className="group flex justify-end">
      <div className="flex max-w-[75%] flex-col items-end gap-2">
        {images.length > 0 && (
          <div className="flex flex-wrap justify-end gap-2">
            {images.map((img, i) => {
              const source = userImageSource(img, sources);
              if (source?.failed) {
                return (
                  <span key={i} className="text-sm text-text-tertiary">
                    {t("chat.imageUnavailable", { name: img.name ?? t("chat.attached") })}
                  </span>
                );
              }
              // Pending history loads render nothing; inline data is immediate.
              if (!source?.src) return null;
              return (
                <button
                  key={i}
                  type="button"
                  aria-label={t("chat.openImage")}
                  onClick={() =>
                    useUiStore.getState().openImagePreview(source.src!, t("chat.attached"))
                  }
                  className="cursor-zoom-in"
                >
                  <img
                    src={source.src}
                    alt={t("chat.attached")}
                    className="max-h-40 rounded-(--radius-md) border border-border-subtle"
                  />
                </button>
              );
            })}
          </div>
        )}
        {text && (
          <div
            ref={bubbleRef}
            className="relative w-full rounded-(--radius-md) border border-border-subtle bg-surface px-4 py-2.5 text-base text-text-primary"
          >
            <div
              id={bodyId}
              ref={textBodyRef}
              style={clamped ? { maxHeight: `${clampMaxPx}px` } : undefined}
              className={`select-text break-words whitespace-pre-wrap motion-reduce:transition-none ${
                clamped ? "user-message-fade-mask overflow-hidden pb-7" : ""
              }`}
            >
              {renderUserText(text, images, sources)}
            </div>
            {overflowing && (
              <div
                className={
                  expanded
                    ? "mt-2 flex justify-end"
                    : "pointer-events-none absolute inset-x-0 bottom-1 z-10 flex justify-end px-2"
                }
              >
                <button
                  type="button"
                  aria-expanded={expanded}
                  aria-controls={bodyId}
                  onClick={toggle}
                  className="pointer-events-auto rounded-(--radius-sm) border border-border-strong bg-surface-raised/95 px-2.5 py-1 text-xs font-medium text-text-primary shadow-sm transition hover:bg-hover focus-visible:shadow-(--focus-ring) focus-visible:outline-none motion-reduce:transition-none"
                >
                  {expanded ? t("chat.showLess") : t("chat.showFullMessage")}
                </button>
              </div>
            )}
          </div>
        )}
        <MessageActions text={text} ts={ts} align="right" />
      </div>
    </div>
  );
}

function TextRow({
  text,
  streaming,
  ts,
  runStartedAt,
}: {
  text: string;
  streaming: boolean;
  ts?: number;
  runStartedAt?: number;
}) {
  return (
    <div className="group">
      <div className="md text-base text-text-primary">
        <Markdown text={text} streaming={streaming} />
      </div>
      {!streaming && <MessageActions text={text} ts={ts} startedAt={runStartedAt} align="left" />}
    </div>
  );
}

function formatDuration(startedAt: number, endedAt: number): string {
  const seconds = Math.max(0, Math.floor((endedAt - startedAt) / 1000));
  if (seconds < 60) return `${seconds}s`;
  return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

/** Policy trace row: the mode auto-resolved a permission (never silent). */
function TraceRow({ optionId }: { optionId: string }) {
  const t = useT();
  return (
    <div className="flex items-center gap-2 py-0.5 text-xs text-text-tertiary">
      <ShieldCheck size={11} className="shrink-0" />
      <span>{t("chat.trace.autoAllowed", { optionId })}</span>
    </div>
  );
}

const COMPACTION_LABEL_KEYS: Record<string, string> = {
  in_progress: "chat.compaction.inProgress",
  completed: "chat.compaction.completed",
  failed: "chat.compaction.failed",
  cancelled: "chat.compaction.cancelled",
};

function CompactionDivider({ item }: { item: CompactionChatItem }) {
  const t = useT();
  const label = t(
    COMPACTION_LABEL_KEYS[item.status ?? "in_progress"] ?? "chat.compaction.completed",
  );
  const failed = item.status === "failed" || item.status === "cancelled";
  return (
    <div className="flex items-center gap-3 py-1">
      <div className="h-px flex-1 bg-border-subtle" />
      <span className="flex items-center gap-1.5 text-xs text-text-tertiary">
        <Layers size={11} className={failed ? "text-danger" : undefined} />
        {label}
        {item.summary && (
          <span title={item.summary} className="max-w-[32ch] truncate">
            {item.summary}
          </span>
        )}
      </span>
      <div className="h-px flex-1 bg-border-subtle" />
    </div>
  );
}

function NoticeRow({ level, message }: { level: string; message: string }) {
  return (
    <div className={`text-sm ${NOTICE_LEVEL_CLASSES[level] ?? "text-text-tertiary"}`}>
      {message}
    </div>
  );
}

interface ImageCandidate {
  dataUrl?: string;
  path?: string;
}

/** Finds an inline/base64/path image anywhere in a tool payload (imagegen). */
function findImageCandidate(value: unknown, depth = 0): ImageCandidate | null {
  if (depth > 4 || value === null || value === undefined) return null;
  if (typeof value === "string") {
    const dataUrl = value.match(/data:image\/[a-z0-9.+-]+;base64,[A-Za-z0-9+/=]+/i);
    if (dataUrl) return { dataUrl: dataUrl[0] };
    const path =
      value.match(/[A-Za-z]:\\[^\n"']+?\.(?:png|jpe?g|webp|gif)/i) ??
      value.match(/\/[^\s"']+?\.(?:png|jpe?g|webp|gif)/i);
    if (path) return { path: path[0] };
    return null;
  }
  if (Array.isArray(value)) {
    for (const entry of value) {
      const found = findImageCandidate(entry, depth + 1);
      if (found) return found;
    }
    return null;
  }
  if (typeof value === "object") {
    const record = value as Record<string, unknown>;
    if (
      typeof record.mimeType === "string" &&
      record.mimeType.startsWith("image/") &&
      typeof record.data === "string"
    ) {
      return { dataUrl: `data:${record.mimeType};base64,${record.data}` };
    }
    for (const key of ["image", "images", "content", "result", "output", "path", "file", "url"]) {
      const found = findImageCandidate(record[key], depth + 1);
      if (found) return found;
    }
  }
  return null;
}

function ToolImage({ candidate, threadId }: { candidate: ImageCandidate; threadId: string }) {
  const t = useT();
  const tooLarge = (value: string) => value.length > 2_500_000;
  const inline = candidate.dataUrl && !tooLarge(candidate.dataUrl) ? candidate.dataUrl : null;
  const [src, setSrc] = useState<string | null>(inline);
  const [failed, setFailed] = useState(false);
  // The thread id scopes the workspace root the backend may read from, so a
  // path or thread change must drop the previous image and load again.
  useEffect(() => {
    setSrc(inline);
    setFailed(false);
    if (inline || !candidate.path) return;
    let cancelled = false;
    readImageDataUrl(candidate.path, threadId)
      .then((url) => {
        if (!cancelled) {
          if (tooLarge(url)) setFailed(true);
          else setSrc(url);
        }
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- inline is derived from the two deps
  }, [candidate.path, candidate.dataUrl, threadId]);
  if (candidate.dataUrl && tooLarge(candidate.dataUrl)) {
    return <span className="text-xs text-text-tertiary">{t("chat.imageTooLarge")}</span>;
  }
  if (failed) return null;
  if (!src) return <span className="text-xs text-text-tertiary">{t("chat.loadingImage")}</span>;
  return (
    <button
      type="button"
      aria-label={t("chat.openImage")}
      title={t("chat.agentGeneratedImage")}
      onClick={() => useUiStore.getState().openImagePreview(src, t("chat.agentGenerated"))}
      className="cursor-zoom-in"
    >
      <img
        src={src}
        alt={t("chat.agentGenerated")}
        className="max-h-64 rounded-(--radius-md) border border-border-subtle"
      />
    </button>
  );
}

function PlanStatusIcon({ status }: { status: PlanEntry["status"] }) {
  if (status === "completed") return <Check size={13} className="mt-0.5 shrink-0 text-success" />;
  if (status === "in_progress")
    return <span className="mt-1.5 h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-accent" />;
  return <span className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full bg-text-tertiary" />;
}

function PlanCard({ entries }: { entries: PlanEntry[] }) {
  const t = useT();
  return (
    <div className="rounded-(--radius-md) border border-border-subtle bg-surface">
      <div className="border-b border-border-subtle px-3 py-1.5 text-xs font-semibold tracking-wider text-text-tertiary uppercase">
        {t("chat.plan")}
      </div>
      <ul className="space-y-1.5 px-3 py-2">
        {entries.map((entry, i) => (
          <li key={i} className="flex items-start gap-2 text-sm">
            <PlanStatusIcon status={entry.status} />
            <span
              className={
                entry.status === "completed"
                  ? "text-text-tertiary line-through"
                  : "text-text-secondary"
              }
            >
              {entry.content}
            </span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Keyboard hint per option kind: A allow once, S always, D decline. */
function keyHint(kind: string): string | null {
  if (kind === "allow_once") return "A";
  if (kind === "allow_always") return "S";
  if (kind.startsWith("reject")) return "D";
  return null;
}

function ApprovalCard({ runId, approval }: { runId: string; approval: ApprovalRequest }) {
  const t = useT();
  const [sent, setSent] = useState(false);
  // Show WHO asks and WHERE: an approval is about this agent in this project.
  const instanceId = useRunsStore((s) => {
    for (const runs of Object.values(s.runsByThread)) {
      const run = runs.find((candidate) => candidate.id === runId);
      if (run) return run.instanceId;
    }
    return null;
  });
  const providerName = useUiStore((s) =>
    instanceId
      ? s.instances.find((instance) => instance.id === instanceId)?.displayName
      : undefined,
  );
  const workspace = useThreadsStore(
    (s) => s.threads.find((thread) => thread.id === s.activeThreadId)?.workspace,
  );
  const respond = (optionId: string | null) => {
    if (sent) return;
    setSent(true);
    runsRespondPermission(runId, approval.requestId, optionId).catch((err) => {
      console.error("runs_respond_permission failed", err);
      setSent(false);
    });
  };
  return (
    <div className="overflow-hidden rounded-(--radius-md) border border-warning">
      <div className="bg-warning/10 px-3 py-1.5 text-xs font-semibold tracking-wider text-warning uppercase">
        {t("chat.approvalNeeded")}
      </div>
      <div className="space-y-2.5 px-3 py-2.5">
        <p className="text-sm text-text-primary">{approval.title}</p>
        <p className="text-xs text-text-tertiary">
          {providerName ?? instanceId ?? t("chat.agent")}
          {workspace ? ` · ${workspace}` : ""}
        </p>
        <div className="flex flex-wrap gap-2">
          {approval.options.map((option) => (
            <Button
              key={option.optionId}
              size="sm"
              variant={
                option.kind.startsWith("allow")
                  ? "primary"
                  : option.kind.startsWith("reject")
                    ? "danger_outline"
                    : "secondary"
              }
              onClick={() => respond(option.optionId)}
              disabled={sent}
            >
              {option.name}
              {option.kind === "allow_always" && (
                <span className="ml-1 text-xs opacity-70">· {t("chat.allowAlwaysScope")}</span>
              )}
              <span className="ml-1 text-xs opacity-60">{keyHint(option.kind)}</span>
            </Button>
          ))}
          <Button size="sm" variant="ghost" onClick={() => respond(null)} disabled={sent}>
            {t("composer.approval.cancel")}
          </Button>
        </div>
        {approval.options.some((option) => option.kind === "allow_always") && (
          <p className="text-xs text-text-tertiary">{t("chat.approvalAlwaysScope")}</p>
        )}
      </div>
    </div>
  );
}

function CrashBanner({
  detail,
  retryText,
  onRetry,
}: {
  detail: string;
  retryText?: string;
  onRetry?: () => void;
}) {
  const [copied, setCopied] = useState(false);
  const t = useT();
  const router = useRouter();
  const authRequired = /authentication required|auth_required|sign in|unauthorized/i.test(detail);
  const copyDiagnostics = () => {
    const text = `pult run failed\n${new Date().toISOString()}\n${detail}`;
    navigator.clipboard
      .writeText(text)
      .then(() => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1500);
      })
      .catch(() => {});
  };
  return (
    <div className="overflow-hidden rounded-(--radius-md) border border-danger">
      <div className="flex items-center gap-2 bg-danger/10 px-3 py-1.5 text-xs font-semibold tracking-wider text-danger uppercase">
        <TriangleAlert size={12} />
        {t("chat.runCrashed")}
      </div>
      <div className="space-y-2 px-3 py-2.5">
        <pre className="overflow-x-auto rounded-(--radius-sm) bg-code-bg p-2 font-mono text-xs whitespace-pre-wrap text-text-secondary">
          {detail}
        </pre>
        <div className="flex flex-wrap items-center gap-2">
          {authRequired && (
            <Button
              size="sm"
              variant="secondary"
              onClick={() => void router.navigate({ to: "/settings/providers" })}
            >
              <LogIn size={12} />
              {t("settings.signIn.signIn")}
            </Button>
          )}
          {onRetry && retryText && (
            <Button size="sm" variant="secondary" onClick={onRetry}>
              <RotateCcw size={12} />
              {t("chat.retryLastMessage")}
            </Button>
          )}
          <Button size="sm" variant="secondary" onClick={copyDiagnostics}>
            {copied ? <Check size={12} /> : <Copy size={12} />}
            {copied ? t("chat.copied") : t("chat.error.copyDiagnostics")}
          </Button>
        </div>
      </div>
    </div>
  );
}

/** Re-sends the failed turn's user text on the thread's selected instance. */
async function retryLastMessage(
  threadId: string,
  runId: string | undefined,
  text: string,
  images: TranscriptImage[],
): Promise<void> {
  // Retry the same turn: the run's own agent first, the user's images kept.
  const run = runId
    ? useRunsStore.getState().runsByThread[threadId]?.find((candidate) => candidate.id === runId)
    : undefined;
  const instanceId = run?.instanceId ?? useUiStore.getState().selectedInstanceId;
  if (!instanceId) return;
  let payload: ImageInput[];
  try {
    // History files are read here; the prompt always gets plain inline bytes.
    payload = await Promise.all(
      images.map(async (image) => {
        const data =
          image.data || !image.attachmentId
            ? image.data
            : await loadHistoryImageBytes(image.attachmentId);
        // A cleared legacy payload or an empty file read must not reach dispatch.
        if (!data) {
          throw new Error(
            translate("chat.imageUnavailable", {
              name: image.name ?? translate("chat.attached"),
            }),
          );
        }
        return { data, mimeType: image.mimeType, name: image.name };
      }),
    );
  } catch (err) {
    useUiStore.getState().setGlobalError({ kind: "protocol", message: localizeIpcError(err) });
    return;
  }
  runsDispatch(threadId, text, instanceId, payload).catch((err) =>
    useUiStore.getState().setGlobalError({ kind: "protocol", message: localizeIpcError(err) }),
  );
}

function FinishDivider({ stopReason }: { stopReason: string }) {
  const t = useT();
  const key = STOP_REASON_KEYS[stopReason];
  return (
    <div className="flex items-center gap-3 py-1">
      <div className="h-px flex-1 bg-border-subtle" />
      <span className="text-xs text-text-tertiary">{key ? t(key) : stopReason}</span>
      <div className="h-px flex-1 bg-border-subtle" />
    </div>
  );
}
