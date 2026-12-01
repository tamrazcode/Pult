import { create } from "zustand";
import type {
  AppEvent,
  CommandInfo,
  ConfigOptionValue,
  ImageInput,
  PermissionOption,
  PlanEntry,
  QueueItem,
  Run,
  SessionConfigOption,
  SessionConfigSelectGroup,
  SessionConfigSelectOption,
  TranscriptImage,
} from "../lib/types";
import { useThreadsStore } from "./threads";
import { useGitStore } from "./git";
import { createRunEventFold } from "./runEventFold";
import type { RunEventFold } from "./runEventFold";
import { threadTimelineItems } from "./threadTimeline";
import type { TimelineRunEntry } from "./threadTimeline";
import {
  appliedEventsForView,
  bindAppliedView,
  earlyThreadForRun,
  evictRun,
  forgetRecentThread,
  forgetThreadRuns,
  isRunEvicted,
  markRunOwned,
  markThreadHydrated,
  ownerThreadForRun,
  recentThreadIdsList,
  rememberEarlyRunThread,
  resetAppliedEvents,
  touchRecentThread,
  unmarkThreadHydrated,
} from "./runHistoryCache";

export { threadTimelineItems };
export type { TimelineRunEntry };

/** A surfaced elicitation awaiting the modal (§5.5). */
export interface ElicitationSurface {
  runId: string;
  requestId: string;
  message: string;
  detail: Record<string, unknown>;
}

/**
 * Run store (§4.2): raw runs per thread plus a RENDER VIEW per run. Views are
 * folded by the shared `createRunEventFold` (live batches and transcript
 * replay share one implementation), so the whole event → UI pipeline stays
 * immutable and unit-testable without a backend. Thread-level state from
 * session updates (slash commands, the message queue) lives beside the run
 * views; `session_info` renames feed the threads store directly.
 */

// ---- render model ----

export interface UserChatItem {
  type: "user";
  text: string;
  images: TranscriptImage[];
  /** Event timestamp (ms) for the hover timestamp. */
  ts?: number;
}

export interface AssistantChatItem {
  type: "assistant";
  text: string;
  streaming: boolean;
  /** Event timestamp (ms) for the hover timestamp. */
  ts?: number;
}

export interface ThoughtChatItem {
  type: "thought";
  text: string;
  streaming: boolean;
  /** Event timestamps bounding the thinking span; duration renders live. */
  startedAt: number;
  endedAt: number;
}

export interface ToolChatItem {
  type: "tool";
  toolCallId: string;
  title: string;
  kind: string;
  status: string;
  locations: string[];
  rawInput?: unknown;
  rawOutput?: unknown;
  content?: unknown;
  /** ACP `_meta`: provider-native subagent hints only. */
  meta?: unknown;
  /** Event timestamp (ms) used to anchor delegated/native subagent cards. */
  ts?: number;
}

export interface NoticeChatItem {
  type: "notice";
  level: string;
  message: string;
  ts?: number;
}

/** Policy trace row: an auto-resolved permission (§5.5, never silent). */
export interface TraceChatItem {
  type: "trace";
  optionId: string;
  ts?: number;
}

/** Context compaction divider: one per compactionId, patched in place. */
export interface CompactionChatItem {
  type: "compaction";
  compactionId: string;
  status?: string;
  summary: string;
  ts?: number;
}

export type ChatItem =
  | UserChatItem
  | AssistantChatItem
  | ThoughtChatItem
  | ToolChatItem
  | NoticeChatItem
  | TraceChatItem
  | CompactionChatItem;

export interface ApprovalRequest {
  requestId: string;
  toolCallId?: string | null;
  title: string;
  options: PermissionOption[];
}

/** `usage_update` detail: context-window fill and optional session cost. */
export interface UsageDetail {
  used?: number;
  size?: number;
  cost?: { amount?: number; currency?: string } | null;
}

export interface RunView {
  items: ChatItem[];
  plan?: PlanEntry[];
  pendingApproval?: ApprovalRequest;
  streaming: boolean;
  stopReason?: string;
  /** Latest session config options (model, thought level, toggles). */
  configOptions?: SessionConfigOption[];
  /** Failure detail from run_finished (crash diagnostics banner). */
  error?: string;
  /** Computed once at run end: latest suggested commit message line. */
  suggestedCommit?: string;
  /** Stored for later milestones; rendered per-thread, not per-run. */
  modeId?: string;
  usage?: UsageDetail;
  /**
   * Terminal seq of a compacted snapshot replayed into `items`; message and
   * thought deltas up to this seq are already folded in and must be ignored.
   */
  hydratedThroughSeq?: number;
}

export function emptyRunView(streaming = false): RunView {
  return { items: [], streaming };
}

// ---- reducer helpers ----

/**
 * Extracts a normalized PlanEntry list when an agent invokes its own native
 * todo/plan tool (TodoWrite, todowrite, write_todos, update_plan, update_steps)
 * so every provider updates the live PlanCard even without ACP `plan` events.
 */
function extractPlanFromTool(title: string, rawInput: unknown): PlanEntry[] | null {
  if (typeof rawInput !== "object" || rawInput === null || Array.isArray(rawInput)) {
    return null;
  }
  const input = rawInput as Record<string, unknown>;
  const list = Array.isArray(input.steps)
    ? input.steps
    : Array.isArray(input.todos)
      ? input.todos
      : Array.isArray(input.plan) && /(?:todo|plan|step)/i.test(title)
        ? input.plan
        : null;
  if (!list || list.length === 0) return null;
  const entries: PlanEntry[] = [];
  for (const raw of list) {
    if (typeof raw !== "object" || raw === null || Array.isArray(raw)) continue;
    const obj = raw as Record<string, unknown>;
    const content = [obj.title, obj.content, obj.step, obj.description]
      .find((v): v is string => typeof v === "string" && v.trim().length > 0)
      ?.trim();
    if (!content) continue;
    const statusRaw = typeof obj.status === "string" ? obj.status.toLowerCase() : "pending";
    const status: PlanEntry["status"] =
      statusRaw === "completed" || statusRaw === "done"
        ? "completed"
        : statusRaw === "in_progress" || statusRaw === "active" || statusRaw === "running"
          ? "in_progress"
          : "pending";
    entries.push({ content, status });
  }
  return entries.length > 0 ? entries : null;
}

/** Fold hook: provider-native todo tools update the live plan. */
const inferPlanFromTool = (title: string, rawInput: unknown): PlanEntry[] | undefined =>
  extractPlanFromTool(title, rawInput) ?? undefined;

/** A delta already folded into a compacted snapshot replay. */
function isCoveredDelta(view: RunView, event: AppEvent): boolean {
  return (
    view.hydratedThroughSeq !== undefined &&
    (event.kind === "agent_message_delta" || event.kind === "agent_thought_delta") &&
    event.seq <= view.hydratedThroughSeq
  );
}

/**
 * Terminal seq when a persisted transcript was compacted: deltas keep only
 * their last seq, so a hole right before a message/thought delta means earlier
 * events were dropped. Only a replay ending in run_finished is authoritative.
 */
function compactedTerminalSeq(events: AppEvent[]): number | undefined {
  let previous = -1;
  let compacted = false;
  for (const event of events) {
    if (
      (event.kind === "agent_message_delta" || event.kind === "agent_thought_delta") &&
      event.seq > previous + 1
    ) {
      compacted = true;
    }
    previous = event.seq;
  }
  const last = events[events.length - 1];
  return compacted && last?.kind === "run_finished" ? last.seq : undefined;
}

/** Streams only ever carry the trailing text item: close any other open one. */
function closeStreamingText(items: ChatItem[]): ChatItem[] {
  let changed = false;
  const next = items.map((item) => {
    if ((item.type === "assistant" || item.type === "thought") && item.streaming) {
      changed = true;
      return { ...item, streaming: false };
    }
    return item;
  });
  return changed ? next : items;
}

/**
 * Pure single-event wrapper over the shared fold. Kept as the reducer's public
 * interface (tests and callers that cannot batch); the store itself folds whole
 * batches through one fold.
 */
export function applyRunEvent(view: RunView, event: AppEvent): RunView {
  const fold = createRunEventFold(view, inferPlanFromTool);
  fold.push(event);
  return fold.finish();
}

// ---- selectors ----

/** The run whose view the timeline shows: latest queued/running, else the last run. */
export function activeRunForThread(runs: Run[] | undefined): Run | undefined {
  if (!runs || runs.length === 0) return undefined;
  let active: Run | undefined;
  for (const run of runs) {
    if (run.status === "running" || run.status === "queued") active = run;
  }
  return active ?? runs[runs.length - 1];
}

/** Human line for the usage banner: "12.3k / 200k tokens · $0.01". */
export function usageLine(usage: UsageDetail | undefined): string | null {
  if (!usage || typeof usage.used !== "number") return null;
  const used = usage.used >= 1000 ? `${(usage.used / 1000).toFixed(1)}k` : String(usage.used);
  let line =
    typeof usage.size === "number"
      ? `${used} / ${(usage.size / 1000).toFixed(0)}k tokens`
      : `${used} tokens`;
  if (usage.cost && typeof usage.cost.amount === "number" && usage.cost.amount > 0) {
    line += ` · $${usage.cost.amount.toFixed(2)}${usage.cost.currency ? ` ${usage.cost.currency}` : ""}`;
  }
  return line;
}

// ---- store ----

interface RunsState {
  runsByThread: Record<string, Run[]>;
  viewsByRun: Record<string, RunView>;
  /** Slash commands the agent advertised, per thread (composer menu). */
  commandsByThread: Record<string, CommandInfo[]>;
  setElicitation: (surface: ElicitationSurface | null) => void;
  /** Answers the head (or one by id); the next queued request is promoted. */
  clearElicitation: (requestId?: string) => void;
  /** Backend-owned message queue per thread (auto-dispatch on run end). */
  queueByThread: Record<string, QueueItem[]>;
  /** Bumped on every live queue update; a stale snapshot must not overwrite it. */
  queueEpochByThread: Record<string, number>;
  /** Runs with Stop pressed; the UI offers force-stop while true. */
  cancellingByRun: Record<string, boolean>;
  markCancelling: (runId: string) => void;
  /** User bubbles shown immediately while the run is dispatching. */
  pendingUserByThread: Record<string, UserChatItem | undefined>;
  setPendingUser: (threadId: string, text: string, images: ImageInput[]) => void;
  clearPendingUser: (threadId: string) => void;
  /** Currently surfaced elicitation, or null (ElicitationModal). */
  activeElicitation: ElicitationSurface | null;
  /** Later requests in arrival order; the head is promoted on answer. */
  elicitationQueue: ElicitationSurface[];
  /** Threads parked on an approval or the surfaced elicitation (sidebar dot). */
  waitingThreadIds: ReadonlySet<string>;
  /** Mode picked per thread, applied when its next run starts ("" = /chat). */
  desiredModeByThread: Record<string, string>;
  /** Remembers the picker's choice before a run exists. */
  setDesiredMode: (threadId: string, modeId: string) => void;
  /** Config picks per thread ("" = the draft on /chat). */
  desiredConfigByThread: Record<string, Record<string, ConfigOptionValue>>;
  setDesiredConfig: (threadId: string, configId: string, value: ConfigOptionValue) => void;
  /** Drops picks the newly selected provider cannot accept. */
  pruneDesiredConfigForInstance: (slot: string, options: SessionConfigOption[]) => void;
  clearDesiredConfig: (threadId: string) => void;
  /** Upserts a run (from runs_dispatch / threads_get) and seeds its view. */
  registerRun: (run: Run) => void;
  /** Rebuilds all views of a thread from the threads_get transcript. */
  hydrateThread: (
    threadId: string,
    runs: Run[],
    events: AppEvent[],
    queue: QueueItem[],
    activeRunId?: string | null,
    desiredMode?: string | null,
    desiredConfig?: Record<string, ConfigOptionValue>,
    /** Live queue epoch captured before the request; a newer epoch wins. */
    queueEpochAtStart?: number,
  ) => void;
  /** Applies a "run:event" payload; seeds a view for unknown runs. */
  receiveRunEvent: (runId: string, event: AppEvent, threadIdHint?: string | null) => void;
  /** Applies a whole coalesced batch in ONE store notification. */
  receiveRunEventsBatch: (runId: string, events: AppEvent[], threadIdHint?: string | null) => void;
  /** Replaces the thread's queue ("queue:update" / threads_get). */
  setQueue: (threadId: string, items: QueueItem[]) => void;
  /** Thread id for a run, or null when unknown (event fan-in helpers). */
  runThreadId: (runId: string) => string | null;
  /** Drops all run/queue state of a removed thread (no live run survives it). */
  dropThreadState: (threadId: string) => void;
}

interface TrimmedHistory {
  runsByThread: Record<string, Run[]>;
  viewsByRun: Record<string, RunView>;
  commandsByThread: Record<string, CommandInfo[]>;
  evictedThreadIds: string[];
}

/**
 * Drops the heavy transcript of threads that are neither active, waiting, nor
 * among the 15 most recently hydrated/opened. Queues,
 * drafts, pending bubbles and user picks are separate maps and stay untouched;
 * event ids and run → thread/instance ownership live in the nonreactive cache.
 */
function trimHistory(s: RunsState): TrimmedHistory | null {
  if (Object.keys(s.runsByThread).length === 0) return null;
  const keep = new Set<string>(recentThreadIdsList());
  const selected = useThreadsStore.getState().activeThreadId;
  if (selected) keep.add(selected);
  for (const threadId of s.waitingThreadIds) keep.add(threadId);
  for (const [threadId, runs] of Object.entries(s.runsByThread)) {
    if (runs.some((run) => run.status === "running" || run.status === "queued")) {
      keep.add(threadId);
    }
  }
  if (s.activeElicitation) {
    const threadId = ownerThreadForRun(s.activeElicitation.runId);
    if (threadId) keep.add(threadId);
  }
  for (const item of s.elicitationQueue) {
    const threadId = ownerThreadForRun(item.runId);
    if (threadId) keep.add(threadId);
  }

  let runsByThread: Record<string, Run[]> | null = null;
  let commandsByThread: Record<string, CommandInfo[]> | null = null;
  const evictedRunIds: string[] = [];
  const evictedThreadIds: string[] = [];
  for (const threadId of Object.keys(s.runsByThread)) {
    if (keep.has(threadId)) continue;
    const runs = s.runsByThread[threadId];
    if (!runs) continue;
    runsByThread ??= { ...s.runsByThread };
    delete runsByThread[threadId];
    if (threadId in s.commandsByThread) {
      commandsByThread ??= { ...s.commandsByThread };
      delete commandsByThread[threadId];
    }
    evictedThreadIds.push(threadId);
    for (const run of runs) evictedRunIds.push(run.id);
  }
  if (evictedThreadIds.length === 0) return null;

  let viewsByRun: Record<string, RunView> | null = null;
  for (const runId of evictedRunIds) {
    if (runId in s.viewsByRun) {
      viewsByRun ??= { ...s.viewsByRun };
      delete viewsByRun[runId];
    }
    evictRun(runId);
  }
  return {
    runsByThread: runsByThread ?? s.runsByThread,
    viewsByRun: viewsByRun ?? s.viewsByRun,
    commandsByThread: commandsByThread ?? s.commandsByThread,
    evictedThreadIds,
  };
}

/** Applies the cache limit to a pending store patch and reports evicted threads. */
function withTrim(
  s: RunsState,
  patch: Partial<RunsState>,
): { patch: Partial<RunsState>; evicted: string[] } {
  const trimmed = trimHistory({ ...s, ...patch });
  if (!trimmed) return { patch, evicted: [] };
  for (const threadId of trimmed.evictedThreadIds) unmarkThreadHydrated(threadId);
  return {
    patch: {
      ...patch,
      runsByThread: trimmed.runsByThread,
      viewsByRun: trimmed.viewsByRun,
      commandsByThread: trimmed.commandsByThread,
    },
    evicted: trimmed.evictedThreadIds,
  };
}

/** A terminal record still needs the stale-snapshot close (single item pass). */
function finalizeTerminalView(view: RunView, run: Run): RunView {
  let next = view;
  if (next.streaming || next.pendingApproval !== undefined) {
    next = { ...next, streaming: false, pendingApproval: undefined };
  }
  const items = closeStreamingText(next.items);
  if (items !== next.items) next = { ...next, items };
  if (!next.stopReason && run.stopReason) next = { ...next, stopReason: run.stopReason };
  if (!next.error && run.error) next = { ...next, error: run.error };
  return next;
}

export const useRunsStore = create<RunsState>((set, get) => ({
  runsByThread: {},
  viewsByRun: {},
  commandsByThread: {},
  queueByThread: {},
  queueEpochByThread: {},
  cancellingByRun: {},
  pendingUserByThread: {},
  activeElicitation: null,
  elicitationQueue: [],
  waitingThreadIds: new Set<string>(),
  desiredModeByThread: {},
  desiredConfigByThread: {},

  runThreadId: (runId) => threadIdForRun(get(), runId) ?? null,

  dropThreadState: (threadId) =>
    set((s) => {
      const runIds = new Set((s.runsByThread[threadId] ?? []).map((r) => r.id));
      for (const runId of runIds) resetAppliedEvents(runId);
      forgetThreadRuns(threadId);
      forgetRecentThread(threadId);
      const viewsByRun = Object.fromEntries(
        Object.entries(s.viewsByRun).filter(([id]) => !runIds.has(id)),
      );
      const runsByThread = { ...s.runsByThread };
      delete runsByThread[threadId];
      const queueByThread = { ...s.queueByThread };
      delete queueByThread[threadId];
      const desiredModeByThread = { ...s.desiredModeByThread };
      delete desiredModeByThread[threadId];
      const desiredConfigByThread = { ...s.desiredConfigByThread };
      delete desiredConfigByThread[threadId];
      const commandsByThread = { ...s.commandsByThread };
      delete commandsByThread[threadId];
      const pendingUserByThread = { ...s.pendingUserByThread };
      delete pendingUserByThread[threadId];
      const cancellingByRun = Object.fromEntries(
        Object.entries(s.cancellingByRun).filter(([id]) => !runIds.has(id)),
      );
      const elicitationQueue = s.elicitationQueue.filter((item) => !runIds.has(item.runId));
      const activeElicitation =
        s.activeElicitation && runIds.has(s.activeElicitation.runId)
          ? (elicitationQueue.shift() ?? null)
          : s.activeElicitation;
      const waitingThreadIds = syncWaitingThreads(
        s.waitingThreadIds,
        { runsByThread, viewsByRun, activeElicitation },
        [
          threadId,
          activeElicitation ? threadIdForRun({ runsByThread }, activeElicitation.runId) : undefined,
        ],
      );
      return {
        runsByThread,
        viewsByRun,
        queueByThread,
        desiredModeByThread,
        desiredConfigByThread,
        commandsByThread,
        pendingUserByThread,
        cancellingByRun,
        activeElicitation,
        elicitationQueue,
        waitingThreadIds,
      };
    }),

  registerRun: (run) =>
    set((s) => {
      const runs = s.runsByThread[run.threadId] ?? [];
      const exists = runs.some((r) => r.id === run.id);
      const nextRuns = exists
        ? runs.map((r) => (r.id === run.id ? run : r))
        : [...runs, run].sort((a, b) => a.idx - b.idx);
      markRunOwned(run.id, run.threadId, run.instanceId);
      touchRecentThread(run.threadId);
      const viewsByRun = { ...s.viewsByRun };
      if (!(run.id in viewsByRun)) {
        resetAppliedEvents(run.id);
        const view = emptyRunView(run.status === "running" || run.status === "queued");
        viewsByRun[run.id] = view;
        bindAppliedView(run.id, view);
      }
      // The real run exists now; the optimistic bubble is replaced by its
      // user_message event (which arrives right after run:started).
      const { [run.threadId]: _dropped, ...pendingUserByThread } = s.pendingUserByThread;
      void _dropped;
      const runsByThread = { ...s.runsByThread, [run.threadId]: nextRuns };
      return {
        runsByThread,
        viewsByRun,
        pendingUserByThread,
        // Early run events land in a seeded view before runs_dispatch resolves;
        // registering the run is when its thread can join the waiting index.
        waitingThreadIds: syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread, viewsByRun, activeElicitation: s.activeElicitation },
          [run.threadId],
        ),
      };
    }),

  setPendingUser: (threadId, text, images) =>
    set((s) => ({
      pendingUserByThread: {
        ...s.pendingUserByThread,
        [threadId]: { type: "user", text, images, ts: Date.now() },
      },
    })),

  clearPendingUser: (threadId) =>
    set((s) => {
      if (!(threadId in s.pendingUserByThread)) return s;
      const { [threadId]: _dropped, ...pendingUserByThread } = s.pendingUserByThread;
      void _dropped;
      return { pendingUserByThread };
    }),

  hydrateThread: (
    threadId,
    runs,
    events,
    queue,
    activeRunId,
    desiredMode,
    desiredConfig,
    queueEpochAtStart,
  ) => {
    markThreadHydrated(threadId);
    let evictedThreads: string[] = [];
    set((s) => {
      // Merge, don't replace: a threads_get snapshot taken before a local
      // runs_dispatch resolved may lack the run that is already streaming.
      // Fetched records win (authoritative status); local extras survive.
      const fetchedIds = new Set(runs.map((run) => run.id));
      const byId = new Map((s.runsByThread[threadId] ?? []).map((r) => [r.id, r]));
      for (const r of runs) {
        const local = byId.get(r.id);
        // A stale snapshot must not resurrect a run the live stream already
        // finished (threads_get reads runs and the active id non-atomically).
        const localDone =
          local !== undefined && local.status !== "running" && local.status !== "queued";
        const fetchedLive = r.status === "running" || r.status === "queued";
        byId.set(r.id, localDone && fetchedLive ? local : r);
      }
      // A run the DB calls active but the runtime no longer holds died with
      // the previous app session: mark it interrupted (crash diagnostics).
      // Only runs the snapshot itself listed can be stale. A run created after
      // the request started is live by definition and must not be failed.
      const records = [...byId.values()].map((r) =>
        fetchedIds.has(r.id) &&
        (r.status === "running" || r.status === "queued") &&
        r.id !== activeRunId
          ? {
              ...r,
              status: "failed" as const,
              stopReason: r.stopReason ?? "failed",
              error: r.error ?? "pult restarted while this run was active",
            }
          : r,
      );
      const sorted = records.sort((a, b) => a.idx - b.idx);
      // One pass over the event log instead of a filter per run: 500 runs x
      // 10k events used to be O(R*E) on every open.
      const eventsByRun = new Map<string, AppEvent[]>();
      for (const event of events) {
        const bucket = eventsByRun.get(event.runId);
        if (bucket) bucket.push(event);
        else eventsByRun.set(event.runId, [event]);
      }
      for (const bucket of eventsByRun.values()) bucket.sort((a, b) => a.seq - b.seq);
      touchRecentThread(threadId);
      const viewsByRun = { ...s.viewsByRun };
      for (const run of sorted) {
        markRunOwned(run.id, threadId, run.instanceId);
        const prior = viewsByRun[run.id];
        // A different published view (evicted transcript, restored fixture)
        // starts a fresh replay; ids bound to the old view must not apply.
        const applied = appliedEventsForView(run.id, prior);
        const runEvents = eventsByRun.get(run.id) ?? [];
        let view = prior ?? emptyRunView(run.status === "running" || run.status === "queued");
        // A compacted snapshot supersedes the live prefix: replay this run from
        // scratch so a partially delivered stream cannot duplicate its text.
        // An older response never replaces a newer replay.
        const compactedThrough = compactedTerminalSeq(runEvents);
        if (
          compactedThrough !== undefined &&
          (view.hydratedThroughSeq === undefined || compactedThrough > view.hydratedThroughSeq)
        ) {
          view = emptyRunView(false);
          const fold = createRunEventFold(view, inferPlanFromTool);
          for (const event of runEvents) {
            fold.push(event);
            applied.add(event.id);
          }
          view = { ...fold.finish(), hydratedThroughSeq: compactedThrough };
        }
        let fold: RunEventFold | null = null;
        for (const event of runEvents) {
          if (applied.has(event.id)) continue;
          if (isCoveredDelta(view, event)) {
            applied.add(event.id);
            continue;
          }
          fold ??= createRunEventFold(view, inferPlanFromTool);
          fold.push(event);
          applied.add(event.id);
        }
        if (fold) view = fold.finish();
        if (run.status !== "running" && run.status !== "queued") {
          view = finalizeTerminalView(view, run);
        }
        viewsByRun[run.id] = view;
        bindAppliedView(run.id, view);
      }
      // Thread-level session state replays from the transcript too.
      let commands = s.commandsByThread[threadId];
      for (const event of events) {
        if (event.kind === "commands_update") commands = event.payload.commands;
      }
      const runsByThread = { ...s.runsByThread, [threadId]: sorted };
      const patch: Partial<RunsState> = {
        runsByThread,
        viewsByRun,
        waitingThreadIds: syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread, viewsByRun, activeElicitation: s.activeElicitation },
          [threadId],
        ),
        commandsByThread:
          commands !== undefined
            ? { ...s.commandsByThread, [threadId]: commands }
            : s.commandsByThread,
        // A live queue:update that arrived after the request started wins over
        // the older snapshot (it may already reflect a removed item).
        queueByThread: {
          ...s.queueByThread,
          [threadId]:
            queueEpochAtStart !== undefined &&
            (s.queueEpochByThread[threadId] ?? 0) !== queueEpochAtStart
              ? (s.queueByThread[threadId] ?? queue)
              : queue,
        },
        desiredModeByThread:
          desiredMode && desiredMode !== s.desiredModeByThread[threadId]
            ? { ...s.desiredModeByThread, [threadId]: desiredMode }
            : s.desiredModeByThread,
        desiredConfigByThread:
          desiredConfig && Object.keys(desiredConfig).length > 0
            ? { ...s.desiredConfigByThread, [threadId]: desiredConfig }
            : s.desiredConfigByThread,
      };
      const trimmed = withTrim(s, patch);
      evictedThreads = trimmed.evicted;
      return trimmed.patch;
    });
    for (const threadId of evictedThreads) {
      useGitStore.getState().evictThreadPatches(threadId);
    }
  },

  receiveRunEventsBatch: (runId, events, threadIdHint) => {
    if (events.length === 0) return;
    let evictedThreads: string[] = [];
    set((s) => {
      // The backend names the thread on the transport; remember it so thread
      // side effects work before runs_dispatch/registerRun lands.
      if (threadIdHint && threadIdForRun(s, runId) === undefined && !isRunEvicted(runId)) {
        rememberEarlyRunThread(runId, threadIdHint);
      }
      const threadId = threadIdForRun(s, runId) ?? (threadIdHint || undefined);
      const priorView = s.viewsByRun[runId];
      // Ownership without a view means the transcript was evicted: late events
      // must not resurrect it, but terminal/queue side effects still land.
      const cold = priorView === undefined && isRunEvicted(runId);
      let applied: Set<string> | null = null;
      const appliedIds = (): Set<string> => {
        applied ??= appliedEventsForView(runId, priorView);
        return applied;
      };

      let view = priorView;
      let fold: RunEventFold | null = null;
      let viewsByRun = s.viewsByRun;
      let runsByThread = s.runsByThread;
      let commandsByThread = s.commandsByThread;
      let activeElicitation = s.activeElicitation;
      let elicitationQueue = s.elicitationQueue;
      let cancellingByRun = s.cancellingByRun;
      let cancellingChanged = false;
      let settled = false;

      const settleRun = (event: Extract<AppEvent, { kind: "run_finished" }>): void => {
        const status =
          event.payload.stopReason === "cancelled"
            ? "cancelled"
            : event.payload.stopReason === "failed"
              ? "failed"
              : "finished";
        runsByThread = mapRunRecord(runsByThread, runId, (r) => ({
          ...r,
          status,
          stopReason: event.payload.stopReason,
          error: event.payload.error ?? r.error,
        }));
        // An unanswered question dies with its run; keeping it would only let
        // the user answer into approval.expired.
        const remaining = elicitationQueue.filter((item) => item.runId !== runId);
        elicitationQueue =
          remaining.length === elicitationQueue.length ? elicitationQueue : remaining;
        if (activeElicitation?.runId === runId) {
          const [next, ...rest] = remaining;
          activeElicitation = next ?? null;
          elicitationQueue = rest;
        }
      };

      for (const event of events) {
        if (event.kind === "run_finished") {
          settled = true;
          if (cancellingByRun[runId]) {
            const { [runId]: _cleared, ...rest } = cancellingByRun;
            void _cleared;
            cancellingByRun = rest;
            cancellingChanged = true;
          }
        }
        // Thread-level session state: slash commands and agent-chosen titles.
        if (event.kind === "commands_update") {
          // An evicted transcript must not regrow its heavy command list; a
          // reopen replays it from the transcript. A pre-register event (hinted
          // thread, run not yet evicted) still seeds the thread's menu.
          if (threadId && (s.runsByThread[threadId] || !isRunEvicted(runId))) {
            commandsByThread = { ...commandsByThread, [threadId]: event.payload.commands };
          }
          continue;
        }
        if (event.kind === "session_info") {
          const title = event.payload.title?.trim();
          // A title that is only the injected prompt preamble is not a title:
          // it would rename the thread to the subagent brief verbatim.
          if (threadId && title && !/<pult_(?:instructions|subagent_context)>?/.test(title)) {
            useThreadsStore.getState().renameThreadLocal(threadId, title);
          }
          continue;
        }
        if (event.kind === "file_changed") {
          // The Git lane refreshes on its own; the body is never retained here.
          continue;
        }
        if (event.kind === "elicitation_request") {
          // The persisted event carries no requestId (only the live
          // elicitation:request IPC event does), so honour one when it travels
          // along and never replace the request already on screen.
          const { requestId } = event.payload as typeof event.payload & { requestId?: unknown };
          if (typeof requestId !== "string" || !requestId) continue;
          if (activeElicitation?.requestId === requestId) continue;
          activeElicitation = {
            runId,
            requestId,
            message: event.payload.message,
            detail: (event.payload.detail ?? {}) as Record<string, unknown>,
          };
          continue;
        }
        if (cold) {
          if (event.kind === "run_finished") settleRun(event);
          continue;
        }
        const seen = appliedIds();
        if (seen.has(event.id)) continue;
        if (view && isCoveredDelta(view, event)) {
          seen.add(event.id);
          continue;
        }
        fold ??= createRunEventFold(view ?? emptyRunView(true), inferPlanFromTool);
        fold.push(event);
        seen.add(event.id);
        if (event.kind === "run_finished") settleRun(event);
      }

      if (fold) {
        const folded = fold.finish();
        if (folded !== priorView) {
          viewsByRun = { ...viewsByRun, [runId]: folded };
          view = folded;
        }
        // Even a no-op fold published this view; tie its fresh ids to it.
        bindAppliedView(runId, view ?? folded);
      }
      // Only an approval appearing/disappearing or a different active
      // elicitation run can change which threads are waiting. Text, command,
      // file and same-run elicitation batches must not scan runs or replace
      // the set (identity is what keeps the sidebar quiet while streaming).
      const approvalChanged =
        Boolean(priorView?.pendingApproval) !== Boolean(view?.pendingApproval);
      const elicitationChanged = activeElicitation?.runId !== s.activeElicitation?.runId;
      let waitingThreadIds = s.waitingThreadIds;
      if (approvalChanged || elicitationChanged) {
        const previousElicitationThreadId =
          elicitationChanged && s.activeElicitation
            ? threadIdForRun(s, s.activeElicitation.runId)
            : undefined;
        const nextElicitationThreadId =
          elicitationChanged && activeElicitation
            ? threadIdForRun({ runsByThread }, activeElicitation.runId)
            : undefined;
        waitingThreadIds = syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread, viewsByRun, activeElicitation },
          [threadId, previousElicitationThreadId, nextElicitationThreadId],
        );
      }

      const patch: Partial<RunsState> = {};
      if (runsByThread !== s.runsByThread) patch.runsByThread = runsByThread;
      if (viewsByRun !== s.viewsByRun) patch.viewsByRun = viewsByRun;
      if (commandsByThread !== s.commandsByThread) patch.commandsByThread = commandsByThread;
      if (activeElicitation !== s.activeElicitation) patch.activeElicitation = activeElicitation;
      if (elicitationQueue !== s.elicitationQueue) patch.elicitationQueue = elicitationQueue;
      if (waitingThreadIds !== s.waitingThreadIds) patch.waitingThreadIds = waitingThreadIds;
      if (cancellingChanged) patch.cancellingByRun = cancellingByRun;
      if (settled) {
        const trimmed = withTrim(s, patch);
        evictedThreads = trimmed.evicted;
        if (trimmed.evicted.length > 0) {
          Object.assign(patch, trimmed.patch);
        }
      }
      return Object.keys(patch).length > 0 ? patch : s;
    });
    for (const threadId of evictedThreads) {
      useGitStore.getState().evictThreadPatches(threadId);
    }
  },

  receiveRunEvent: (runId, event, threadIdHint) =>
    get().receiveRunEventsBatch(runId, [event], threadIdHint),
  markCancelling: (runId) =>
    set((s) => ({
      cancellingByRun: { ...s.cancellingByRun, [runId]: true },
    })),

  setQueue: (threadId, items) =>
    set((s) => ({
      queueByThread: { ...s.queueByThread, [threadId]: items },
      queueEpochByThread: {
        ...s.queueEpochByThread,
        [threadId]: (s.queueEpochByThread[threadId] ?? 0) + 1,
      },
    })),
  setElicitation: (surface) =>
    set((s) => {
      const previousThreadId = s.activeElicitation
        ? threadIdForRun(s, s.activeElicitation.runId)
        : undefined;
      const sync = (activeElicitation: ElicitationSurface | null) =>
        syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread: s.runsByThread, viewsByRun: s.viewsByRun, activeElicitation },
          [
            previousThreadId,
            activeElicitation ? threadIdForRun(s, activeElicitation.runId) : undefined,
          ],
        );
      if (!surface) {
        return { activeElicitation: null, elicitationQueue: [], waitingThreadIds: sync(null) };
      }
      if (s.activeElicitation?.requestId === surface.requestId) {
        return { activeElicitation: surface, waitingThreadIds: sync(surface) };
      }
      if (s.elicitationQueue.some((item) => item.requestId === surface.requestId)) return {};
      if (!s.activeElicitation) {
        return { activeElicitation: surface, waitingThreadIds: sync(surface) };
      }
      // A second question must not hide the first: queue it until answered.
      return { elicitationQueue: [...s.elicitationQueue, surface] };
    }),
  clearElicitation: (requestId) =>
    set((s) => {
      if (requestId && s.activeElicitation && s.activeElicitation.requestId !== requestId) {
        return {
          elicitationQueue: s.elicitationQueue.filter((item) => item.requestId !== requestId),
        };
      }
      const [next, ...rest] = s.elicitationQueue;
      const activeElicitation = next ?? null;
      return {
        activeElicitation,
        elicitationQueue: rest,
        waitingThreadIds: syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread: s.runsByThread, viewsByRun: s.viewsByRun, activeElicitation },
          [
            s.activeElicitation ? threadIdForRun(s, s.activeElicitation.runId) : undefined,
            next ? threadIdForRun(s, next.runId) : undefined,
          ],
        ),
      };
    }),
  setDesiredMode: (threadId, modeId) =>
    set((s) => ({
      desiredModeByThread: { ...s.desiredModeByThread, [threadId]: modeId },
    })),
  setDesiredConfig: (threadId, configId, value) =>
    set((s) => ({
      desiredConfigByThread: {
        ...s.desiredConfigByThread,
        [threadId]: { ...s.desiredConfigByThread[threadId], [configId]: value },
      },
    })),
  pruneDesiredConfigForInstance: (slot, options) =>
    set((s) => {
      const current = s.desiredConfigByThread[slot];
      if (!current) return s;
      const next: Record<string, ConfigOptionValue> = {};
      for (const [id, value] of Object.entries(current)) {
        const option = options.find((candidate) => candidate.id === id);
        if (option && configValueFits(option, value)) next[id] = value;
      }
      const desiredConfigByThread = { ...s.desiredConfigByThread };
      if (Object.keys(next).length === 0) delete desiredConfigByThread[slot];
      else desiredConfigByThread[slot] = next;
      return { desiredConfigByThread };
    }),
  clearDesiredConfig: (threadId) =>
    set((s) => {
      const desiredConfigByThread = { ...s.desiredConfigByThread };
      delete desiredConfigByThread[threadId];
      return { desiredConfigByThread };
    }),
}));

/** True when a persisted value is still one of the option's advertised values. */
function configValueFits(option: SessionConfigOption, value: ConfigOptionValue): boolean {
  if (option.type === "boolean") return typeof value === "boolean";
  if (typeof value !== "string") return false;
  const first = option.options[0];
  const flat =
    first && "group" in first
      ? (option.options as SessionConfigSelectGroup[]).flatMap((group) => group.options)
      : (option.options as SessionConfigSelectOption[]);
  return flat.some((candidate) => candidate.value === value);
}

/** Sidebar truth: a registered run is parked on an approval or the surfaced elicitation. */
function threadIsWaiting(
  s: {
    runsByThread: Record<string, Run[]>;
    viewsByRun: Record<string, RunView>;
    activeElicitation: ElicitationSurface | null;
  },
  threadId: string | undefined,
): boolean {
  if (!threadId) return false;
  return (s.runsByThread[threadId] ?? []).some(
    (run) =>
      Boolean(s.viewsByRun[run.id]?.pendingApproval) || s.activeElicitation?.runId === run.id,
  );
}

/**
 * Re-derives the waiting flag for just the affected threads. Returns the same
 * set when nothing changed, so ordinary events never re-render the sidebar.
 */
function syncWaitingThreads(
  waiting: ReadonlySet<string>,
  s: {
    runsByThread: Record<string, Run[]>;
    viewsByRun: Record<string, RunView>;
    activeElicitation: ElicitationSurface | null;
  },
  threadIds: Array<string | undefined>,
): ReadonlySet<string> {
  let next: Set<string> | null = null;
  for (const threadId of threadIds) {
    if (!threadId) continue;
    const isWaiting = threadIsWaiting(s, threadId);
    if (isWaiting === waiting.has(threadId)) continue;
    next ??= new Set(waiting);
    if (isWaiting) next.add(threadId);
    else next.delete(threadId);
  }
  return next ?? waiting;
}

function threadIdForRun(
  s: { runsByThread: Record<string, Run[]> },
  runId: string,
): string | undefined {
  for (const [threadId, runs] of Object.entries(s.runsByThread)) {
    if (runs.some((r) => r.id === runId)) return threadId;
  }
  return ownerThreadForRun(runId) ?? earlyThreadForRun(runId);
}

/** Patches one run record in place (immutably) across all threads. */
function mapRunRecord(
  runsByThread: Record<string, Run[]>,
  runId: string,
  patch: (run: Run) => Run,
): Record<string, Run[]> {
  let changed = false;
  const next: Record<string, Run[]> = {};
  for (const [threadId, runs] of Object.entries(runsByThread)) {
    if (!runs.some((r) => r.id === runId)) {
      next[threadId] = runs;
      continue;
    }
    changed = true;
    next[threadId] = runs.map((r) => (r.id === runId ? patch(r) : r));
  }
  return changed ? next : runsByThread;
}
