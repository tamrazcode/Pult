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
import { ChevronDown, Layers, MessageSquare } from "lucide-react";
import { useT } from "../../lib/i18n";
import { useRunsStore } from "../../stores/runs";
import { useThreadTimeline, type TimelineRow } from "../../stores/threadTimeline";
import { useSubagentsStore, isTaskActive, useThreadSubagents } from "../../stores/subagents";
import { SubagentCard } from "./SubagentCard";
import { SubagentGroupCard } from "./SubagentGroupCard";
import { NativeSubagentCard } from "./NativeSubagentCard";
import { useUserImageSources, userImageSource, type LoadedImage } from "./userImageSources";
import {
  collectNativeSubagents,
  isNativeSubagentItem,
  nativeSubagentInfo,
} from "../../lib/nativeSubagents";
import type { DelegatedTask, PlanEntry, RunStatus, TranscriptImage } from "../../lib/types";
import { useSettingsStore } from "../../stores/settings";
import { useUiStore } from "../../stores/ui";
import type { ChatItem, CompactionChatItem, RunView } from "../../stores/runs";
import { normalizeToolKind } from "../../lib/toolDetails";
import { matchesBinding } from "../../lib/hotkeys";
import { useGitStore } from "../../stores/git";
import Markdown from "./Markdown";
import { ThreadSearchBar } from "./ThreadSearchBar";
import { HistoryTicks, type HistoryTick } from "./HistoryTicks";
import { PlanCard } from "./PlanCard";
import { ApprovalCard } from "./ApprovalCard";
import { ActionGroupRow, TraceRow, isActionItem } from "./ActionGroupRow";
import {
  CrashBanner,
  FinishDivider,
  MessageActions,
  ThinkingAscii,
  ThinkingRow,
  WorkingTimer,
  retryLastMessage,
} from "./TurnFooter";

export { ThinkingAscii, formatElapsed } from "./TurnFooter";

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

export function MessagesTimeline({
  threadId,
  composerOverlay = false,
  composerClearance = 0,
}: {
  threadId?: string;
  /** The frosted composer floats over the transcript; clear its height. */
  composerOverlay?: boolean;
  /** Measured overlay height; the transcript keeps this much space below. */
  composerClearance?: number;
}) {
  const clearance = composerOverlay ? Math.max(160, composerClearance + 24) : 0;
  const t = useT();
  const { runs, views, entries, activeRun, view, plan, planRunId } = useThreadTimeline(threadId);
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
    (plan?.length ?? 0) > 0 ||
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
  // Composer growth changes scrollHeight without resizing the scroll container:
  // a bottom-pinned transcript must stay pinned, and an off-bottom reader gets
  // the jump button back.
  useLayoutEffect(() => {
    if (clearance <= 0) return;
    const container = scrollRef.current;
    if (!container) return;
    if (isAtBottomRef.current) {
      container.scrollTop = container.scrollHeight;
    } else {
      setShowScrollToEnd(
        container.scrollHeight - container.scrollTop - container.clientHeight >= 48,
      );
    }
  }, [clearance]);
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
          <div
            data-chat-content
            className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-6 pt-6 pb-7"
            style={clearance > 0 ? { paddingBottom: clearance } : undefined}
          >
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
          data-chat-content
          className="mx-auto flex w-full max-w-3xl flex-col gap-3 px-6 pt-6 pb-7"
          style={clearance > 0 ? { paddingBottom: clearance } : undefined}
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
              plan={plan}
              planRunId={planRunId}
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

          {plan &&
            plan.length > 0 &&
            planRunId &&
            !entries.some((entry) => entry.runId === planRunId) && <PlanCard entries={plan} />}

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
          style={clearance > 0 ? { bottom: clearance } : undefined}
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

function isZeroSecondThought(item: ChatItem): boolean {
  return (
    item.type === "thought" &&
    !item.streaming &&
    (item.text.trim().length === 0 ||
      Math.floor(Math.max(0, item.endedAt - item.startedAt) / 1000) === 0)
  );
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
  plan,
  planRunId,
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
  plan?: PlanEntry[];
  planRunId?: string;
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
    // The plan belongs to the run that published it: it sits at that run's
    // end and scrolls with history instead of hanging over the composer.
    if (plan && plan.length > 0 && planRunId === segment.runId) {
      rows.push(
        <div key={`plan-${segment.runId}`}>
          <PlanCard entries={plan} />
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
