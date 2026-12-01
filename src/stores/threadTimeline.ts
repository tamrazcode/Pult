import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import type { PlanEntry, Run } from "../lib/types";
import { activeRunForThread, useRunsStore } from "./runs";
import type { ChatItem, RunView } from "./runs";

/**
 * Thread timeline projection. It lives beside the run store so the transcript
 * can subscribe to exactly this thread's RunView refs: a background thread
 * that streams must not commit the foreground timeline.
 */

export interface TimelineRunEntry {
  run: Run;
  view: RunView;
  items: Array<{ key: string; item: ChatItem; showCaret: boolean }>;
}

export interface TimelineRow {
  key: string;
  runId: string;
  item: ChatItem;
  showCaret: boolean;
}

/** React key: run-scoped so tool/compaction ids never collide across runs. */
function timelineKey(runId: string, item: ChatItem, index: number): string {
  const suffix =
    item.type === "tool"
      ? `tool-${item.toolCallId}`
      : item.type === "compaction"
        ? `comp-${item.compactionId}`
        : `i-${index}`;
  return `${runId}:${suffix}`;
}

const EMPTY_VIEW: RunView = { items: [], streaming: false };

interface CachedRunRows {
  view: RunView;
  rows: TimelineRow[];
}

/**
 * Finished runs keep their Run and RunView identity, so their rows are
 * reused; only the streaming run rebuilds them. The caret is added on a
 * copy, never by mutating a cached row.
 */
const rowsByRun = new WeakMap<Run, CachedRunRows>();

function timelineRunRows(run: Run, view: RunView): CachedRunRows {
  const cached = rowsByRun.get(run);
  if (cached && cached.view === view) return cached;
  const rows = view.items.map((item, index) => ({
    key: timelineKey(run.id, item, index),
    runId: run.id,
    item,
    showCaret: false,
  }));
  const cache = { view, rows };
  rowsByRun.set(run, cache);
  return cache;
}

/** Every run of a thread, index order, merged into one transcript. */
export function threadTimelineItems(
  runs: Run[] | undefined,
  views: Record<string, RunView>,
): TimelineRow[] {
  if (!runs || runs.length === 0) return [];
  const sorted = [...runs].sort((a, b) => a.idx - b.idx);
  const rows: TimelineRow[] = [];
  for (const run of sorted) {
    const cached = timelineRunRows(run, views[run.id] ?? EMPTY_VIEW);
    for (const row of cached.rows) rows.push(row);
  }
  const active = activeRunForThread(sorted);
  const last = rows[rows.length - 1];
  if (last && active && last.runId === active.id && (views[active.id] ?? EMPTY_VIEW).streaming) {
    rows[rows.length - 1] = { ...last, showCaret: true };
  }
  return rows;
}

/** Latest plan published anywhere in the thread; a new run must not hide it. */
export function latestThreadPlan(
  runs: Run[] | undefined,
  views: Record<string, RunView>,
): { runId: string; entries: PlanEntry[] } | undefined {
  if (!runs || runs.length === 0) return undefined;
  let latest: Run | undefined;
  for (const run of runs) {
    // A missing plan means this run never published one; an explicit empty
    // plan clears an older card and must win.
    if (views[run.id]?.plan === undefined) continue;
    if (!latest || run.idx > latest.idx) latest = run;
  }
  const entries = latest ? views[latest.id]?.plan : undefined;
  return latest && entries ? { runId: latest.id, entries } : undefined;
}

export interface ThreadTimeline {
  runs: Run[] | undefined;
  /** Views of this thread's runs, keyed by run id (ticks and banners). */
  views: Record<string, RunView>;
  entries: TimelineRow[];
  activeRun: Run | undefined;
  /** View of the active run: approval, crash and streaming banners. */
  view: RunView | undefined;
  /** Latest plan across the whole thread, so later runs keep showing it. */
  plan: PlanEntry[] | undefined;
  /** Run whose end the plan card belongs to (keeps it in transcript order). */
  planRunId: string | undefined;
}

const NO_VIEW_REFS: Array<RunView | undefined> = [];
const NO_VIEWS: Record<string, RunView> = {};
const NO_ROWS: TimelineRow[] = [];

/**
 * Subscribes to this thread's runs and the RunView refs behind them only.
 * `useShallow` compares those refs, so another thread's stream notification
 * leaves the transcript untouched while this thread's own view still updates.
 */
export function useThreadTimeline(threadId: string | undefined): ThreadTimeline {
  const runs = useRunsStore((s) => (threadId ? s.runsByThread[threadId] : undefined));
  const viewRefs = useRunsStore(
    useShallow((s) =>
      runs && runs.length > 0 ? runs.map((run) => s.viewsByRun[run.id]) : NO_VIEW_REFS,
    ),
  );
  const views = useMemo(() => {
    if (!runs || runs.length === 0) return NO_VIEWS;
    const byId: Record<string, RunView> = {};
    runs.forEach((run, index) => {
      const view = viewRefs[index];
      if (view) byId[run.id] = view;
    });
    return byId;
  }, [runs, viewRefs]);
  const entries = useMemo(
    () => (runs && runs.length > 0 ? threadTimelineItems(runs, views) : NO_ROWS),
    [runs, views],
  );
  const activeRun = activeRunForThread(runs);
  const latestPlan = useMemo(() => latestThreadPlan(runs, views), [runs, views]);
  return {
    runs,
    views,
    entries,
    activeRun,
    view: activeRun ? views[activeRun.id] : undefined,
    plan: latestPlan?.entries,
    planRunId: latestPlan?.runId,
  };
}
