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

/** A surfaced elicitation awaiting the modal (§5.5). */
export interface ElicitationSurface {
  runId: string;
  requestId: string;
  message: string;
  detail: Record<string, unknown>;
}

/**
 * Run store (§4.2): raw runs per thread plus a RENDER VIEW per run. The view
 * is produced by the pure reducer `applyRunEvent`, so the whole event → UI
 * pipeline is immutable and unit-testable without a backend. Thread-level
 * state from session updates (slash commands, the message queue) lives beside
 * the run views; `session_info` renames feed the threads store directly.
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

/** One file the agent touched via the fs callbacks. */
export interface FileChange {
  runId: string;
  path: string;
  diff: string;
  added: number;
  removed: number;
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

function defined<T>(value: T | null | undefined): T | undefined {
  return value === null || value === undefined ? undefined : value;
}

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

/** Appends a delta to the trailing item of `type`, creating one when the tail
 * is missing or misordered (e.g. text resuming after a tool row). */
function appendTextDelta(
  items: ChatItem[],
  type: "assistant" | "thought",
  delta: string,
  ts: number,
  startedAt?: number,
): ChatItem[] {
  const last = items[items.length - 1];
  if (last && last.type === type) {
    const next = [...items];
    if (type === "thought") {
      const thought = last as ThoughtChatItem;
      next[next.length - 1] = { ...thought, text: thought.text + delta, endedAt: ts };
    } else {
      next[next.length - 1] = { ...last, text: last.text + delta };
    }
    return next;
  }
  const closed = closeStreamingText(items);
  return [
    ...closed,
    type === "assistant"
      ? { type: "assistant", text: delta, streaming: true, ts }
      : {
          type: "thought",
          text: delta,
          streaming: true,
          startedAt: startedAt ?? ts,
          endedAt: ts,
        },
  ];
}

function findToolIndex(items: ChatItem[], toolCallId: string): number {
  return items.findIndex((item) => item.type === "tool" && item.toolCallId === toolCallId);
}

function findCompactionIndex(items: ChatItem[], compactionId: string): number {
  return items.findIndex(
    (item) => item.type === "compaction" && item.compactionId === compactionId,
  );
}

/** Latest "Suggested commit message: …" line, computed once at run end. */
function suggestedCommitFromItems(items: ChatItem[]): string | undefined {
  let suggestion: string | undefined;
  for (const item of items) {
    if (item.type !== "assistant") continue;
    for (const line of item.text.split("\n")) {
      const match = /^suggested commit(?: message)?:\s*(.+)$/i.exec(line.trim());
      if (match) suggestion = match[1].trim();
    }
  }
  return suggestion;
}

/**
 * Pure reducer: folds one run event into a RunView. Never mutates `view`;
 * returns it unchanged when the event carries no render-relevant state.
 */
export function applyRunEvent(view: RunView, event: AppEvent): RunView {
  switch (event.kind) {
    case "user_message":
      return {
        ...view,
        items: [
          ...view.items,
          {
            type: "user",
            text: event.payload.text,
            images: event.payload.images,
            ts: event.ts,
          },
        ],
      };

    case "agent_message_delta":
      return {
        ...view,
        items: appendTextDelta(view.items, "assistant", event.payload.delta, event.ts),
      };

    case "agent_thought_delta":
      return {
        ...view,
        items: appendTextDelta(
          view.items,
          "thought",
          event.payload.delta,
          event.ts,
          event.payload.startedAt,
        ),
      };

    case "tool_call": {
      const payload = event.payload;
      const idx = findToolIndex(view.items, payload.toolCallId);
      if (idx >= 0) {
        // Redelivery of the same tool call: patch the existing row.
        const existing = view.items[idx];
        if (existing.type !== "tool") return view;
        const patched: ToolChatItem = {
          ...existing,
          title: payload.title || existing.title,
          kind: payload.kind || existing.kind,
          status: payload.status || existing.status,
          locations: payload.locations.length > 0 ? payload.locations : existing.locations,
          rawInput: defined(payload.rawInput) ?? existing.rawInput,
          meta: defined(payload.meta) ?? existing.meta,
          ts: existing.ts ?? event.ts,
        };
        const items = [...view.items];
        items[idx] = patched;
        return { ...view, items };
      }
      const toolItem: ToolChatItem = {
        type: "tool",
        toolCallId: payload.toolCallId,
        title: payload.title,
        kind: payload.kind,
        status: payload.status,
        locations: payload.locations,
        rawInput: defined(payload.rawInput),
        meta: defined(payload.meta),
        ts: event.ts,
      };
      return { ...view, items: [...closeStreamingText(view.items), toolItem] };
    }

    case "tool_call_update": {
      const payload = event.payload;
      const idx = findToolIndex(view.items, payload.toolCallId);
      if (idx < 0) return view; // update without a matching row: nothing to patch
      const existing = view.items[idx];
      if (existing.type !== "tool") return view;
      const patched: ToolChatItem = {
        ...existing,
        status: payload.status ?? existing.status,
        content: defined(payload.content) ?? existing.content,
        rawOutput: defined(payload.rawOutput) ?? existing.rawOutput,
        meta: defined(payload.meta) ?? existing.meta,
      };
      const items = [...view.items];
      items[idx] = patched;
      return { ...view, items };
    }

    case "plan":
      return { ...view, plan: event.payload.entries };

    case "approval_request":
      return {
        ...view,
        pendingApproval: {
          requestId: event.payload.requestId,
          toolCallId: event.payload.toolCallId ?? null,
          title: event.payload.title,
          options: event.payload.options,
        },
      };

    case "approval_response": {
      const pending = view.pendingApproval;
      if (!pending || pending.requestId !== event.payload.requestId) {
        // No card was showing: the policy resolved this locally — trace row.
        const optionId = event.payload.optionId;
        if (event.payload.auto && optionId) {
          return { ...view, items: [...view.items, { type: "trace", optionId, ts: event.ts }] };
        }
        return view;
      }
      return { ...view, pendingApproval: undefined };
    }

    case "run_finished": {
      const items = closeStreamingText(view.items);
      const next: RunView = {
        ...view,
        items,
        streaming: false,
        stopReason: event.payload.stopReason,
        pendingApproval: undefined,
      };
      const suggestedCommit = suggestedCommitFromItems(items);
      if (suggestedCommit) next.suggestedCommit = suggestedCommit;
      const error = defined(event.payload.error);
      return error ? { ...next, error } : next;
    }

    case "notice":
      return {
        ...view,
        items: [
          ...view.items,
          {
            type: "notice",
            level: event.payload.level,
            message: event.payload.message,
            ts: event.ts,
          },
        ],
      };

    case "compaction": {
      const payload = event.payload;
      const compactionId = payload.compactionId ?? "default";
      const idx = findCompactionIndex(view.items, compactionId);
      const existing = idx >= 0 ? (view.items[idx] as CompactionChatItem) : undefined;
      const summary = defined(payload.summaryReplace);
      const append = defined(payload.summaryAppend);
      const nextSummary =
        summary !== undefined
          ? summary
          : append !== undefined && existing
            ? existing.summary + append
            : append !== undefined
              ? append
              : (existing?.summary ?? "");
      const status = defined(payload.status) ?? existing?.status;
      const item: CompactionChatItem = {
        type: "compaction",
        compactionId,
        status,
        summary: nextSummary,
        ts: existing?.ts ?? event.ts,
      };
      const items = [...view.items];
      if (idx >= 0) items[idx] = item;
      else items.push(item);
      return { ...view, items };
    }

    case "mode_change":
      return { ...view, modeId: event.payload.modeId };

    case "usage":
      return { ...view, usage: event.payload.detail as UsageDetail };

    case "config_options":
      return { ...view, configOptions: event.payload.options };

    // Thread-level session state: intercepted by the store before the
    // reducer runs, so the run view itself is unchanged.
    case "commands_update":
    case "session_info":
    case "file_changed":
    case "elicitation_request":
      return view;
  }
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

export interface TimelineRunEntry {
  run: Run;
  view: RunView;
  items: Array<{ key: string; item: ChatItem; showCaret: boolean }>;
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

/** Every run of a thread, index order, merged into one transcript. */
export function threadTimelineItems(
  runs: Run[] | undefined,
  views: Record<string, RunView>,
): Array<{ key: string; runId: string; item: ChatItem; showCaret: boolean }> {
  if (!runs || runs.length === 0) return [];
  const sorted = [...runs].sort((a, b) => a.idx - b.idx);
  const entries: TimelineRunEntry[] = sorted.map((run) => {
    const view = views[run.id] ?? emptyRunView(false);
    return {
      run,
      view,
      items: view.items.map((item, index) => ({
        key: timelineKey(run.id, item, index),
        item,
        showCaret: false,
      })),
    };
  });
  const rows = entries.flatMap(({ run, items }) =>
    items.map(({ key, item, showCaret }) => ({ key, runId: run.id, item, showCaret })),
  );
  const active = activeRunForThread(sorted);
  const last = rows[rows.length - 1];
  if (last && active && last.runId === active.id && views[active.id]?.streaming) {
    last.showCaret = true;
  }
  return rows;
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
  /** Event ids already folded into a run view, so re-hydration never replays. */
  appliedEvents: Record<string, Set<string>>;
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
  /** Files the agent touched via fs callbacks (Changed-files projection). */
  filesByThread: Record<string, FileChange[]>;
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
  receiveRunEvent: (runId: string, event: AppEvent) => void;
  /** Applies a whole coalesced batch in ONE store notification. */
  receiveRunEventsBatch: (runId: string, events: AppEvent[]) => void;
  /** Replaces the thread's queue ("queue:update" / threads_get). */
  setQueue: (threadId: string, items: QueueItem[]) => void;
  /** Thread id for a run, or null when unknown (event fan-in helpers). */
  runThreadId: (runId: string) => string | null;
  /** Drops all run/queue state of a removed thread (no live run survives it). */
  dropThreadState: (threadId: string) => void;
}

export const useRunsStore = create<RunsState>((set, get) => ({
  runsByThread: {},
  viewsByRun: {},
  appliedEvents: {},
  commandsByThread: {},
  filesByThread: {},
  queueByThread: {},
  queueEpochByThread: {},
  cancellingByRun: {},
  pendingUserByThread: {},
  activeElicitation: null,
  elicitationQueue: [],
  waitingThreadIds: new Set<string>(),
  desiredModeByThread: {},
  desiredConfigByThread: {},

  runThreadId: (runId) => {
    for (const [threadId, runs] of Object.entries(get().runsByThread)) {
      if (runs.some((r) => r.id === runId)) return threadId;
    }
    return null;
  },

  dropThreadState: (threadId) =>
    set((s) => {
      const runIds = new Set((s.runsByThread[threadId] ?? []).map((r) => r.id));
      const viewsByRun = Object.fromEntries(
        Object.entries(s.viewsByRun).filter(([id]) => !runIds.has(id)),
      );
      const appliedEvents = Object.fromEntries(
        Object.entries(s.appliedEvents).filter(([id]) => !runIds.has(id)),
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
      const filesByThread = { ...s.filesByThread };
      delete filesByThread[threadId];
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
        appliedEvents,
        queueByThread,
        desiredModeByThread,
        desiredConfigByThread,
        commandsByThread,
        filesByThread,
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
      const viewsByRun = { ...s.viewsByRun };
      if (!exists && !(run.id in viewsByRun)) {
        viewsByRun[run.id] = emptyRunView(run.status === "running" || run.status === "queued");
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
  ) =>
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
      const eventsByRun = new Map<string, typeof events>();
      for (const event of events) {
        const bucket = eventsByRun.get(event.runId);
        if (bucket) bucket.push(event);
        else eventsByRun.set(event.runId, [event]);
      }
      for (const bucket of eventsByRun.values()) bucket.sort((a, b) => a.seq - b.seq);
      const viewsByRun = { ...s.viewsByRun };
      const appliedEvents = { ...s.appliedEvents };
      for (const run of sorted) {
        const runEvents = eventsByRun.get(run.id) ?? [];
        let view =
          viewsByRun[run.id] ?? emptyRunView(run.status === "running" || run.status === "queued");
        const applied = new Set(appliedEvents[run.id] ?? []);
        // A compacted snapshot supersedes the live prefix: replay this run from
        // scratch so a partially delivered stream cannot duplicate its text.
        // An older response never replaces a newer replay.
        const compactedThrough = compactedTerminalSeq(runEvents);
        if (
          compactedThrough !== undefined &&
          (view.hydratedThroughSeq === undefined || compactedThrough > view.hydratedThroughSeq)
        ) {
          view = emptyRunView(false);
          for (const e of runEvents) {
            view = applyRunEvent(view, e);
            applied.add(e.id);
          }
          view = { ...view, hydratedThroughSeq: compactedThrough };
        }
        for (const e of runEvents) {
          if (applied.has(e.id)) continue;
          if (isCoveredDelta(view, e)) {
            applied.add(e.id);
            continue;
          }
          view = applyRunEvent(view, e);
          applied.add(e.id);
        }
        appliedEvents[run.id] = applied;
        if (run.status !== "running" && run.status !== "queued") {
          view = {
            ...view,
            items: closeStreamingText(view.items),
            streaming: false,
            pendingApproval: undefined,
          };
          if (!view.stopReason && run.stopReason) view = { ...view, stopReason: run.stopReason };
          if (!view.error && run.error) view = { ...view, error: run.error };
        }
        viewsByRun[run.id] = view;
      }
      // Thread-level session state replays from the transcript too.
      let commands = s.commandsByThread[threadId];
      const files: FileChange[] = [];
      for (const e of events) {
        if (e.kind === "commands_update") commands = e.payload.commands;
        if (e.kind === "file_changed") {
          const i = files.findIndex((f) => f.path === e.payload.path);
          const change: FileChange = {
            runId: e.runId,
            path: e.payload.path,
            diff: e.payload.diff,
            added: e.payload.added,
            removed: e.payload.removed,
          };
          if (i >= 0) files[i] = change;
          else files.push(change);
        }
      }
      // A threads_get snapshot can be older than the live stream (C10): keep
      // changes it does not know yet. Runs are ordered by idx, so a later run
      // wins; for the same run the snapshot stays authoritative.
      const runOrder = new Map(sorted.map((r, i) => [r.id, i]));
      for (const live of s.filesByThread[threadId] ?? []) {
        const i = files.findIndex((f) => f.path === live.path);
        if (i < 0) {
          files.push(live);
          continue;
        }
        const liveOrder = runOrder.get(live.runId);
        if (liveOrder !== undefined && liveOrder > (runOrder.get(files[i].runId) ?? -1)) {
          files[i] = live;
        }
      }
      const runsByThread = { ...s.runsByThread, [threadId]: sorted };
      return {
        runsByThread,
        viewsByRun,
        appliedEvents,
        waitingThreadIds: syncWaitingThreads(
          s.waitingThreadIds,
          { runsByThread, viewsByRun, activeElicitation: s.activeElicitation },
          [threadId],
        ),
        commandsByThread:
          commands !== undefined
            ? { ...s.commandsByThread, [threadId]: commands }
            : s.commandsByThread,
        filesByThread: { ...s.filesByThread, [threadId]: files },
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
    }),

  receiveRunEventsBatch: (runId, events) =>
    set((s) => {
      if (events.length === 0) return s;
      const threadId = threadIdForRun(s, runId);
      let view = s.viewsByRun[runId] ?? emptyRunView(true);
      let runsByThread = s.runsByThread;
      let commandsByThread = s.commandsByThread;
      let filesByThread = s.filesByThread;
      let activeElicitation = s.activeElicitation;
      let elicitationQueue = s.elicitationQueue;
      let applied: Set<string> | null = null;
      let viewChanged = false;
      let cancellingByRun = s.cancellingByRun;
      let cancellingChanged = false;
      for (const event of events) {
        if (event.kind === "run_finished" && cancellingByRun[runId]) {
          const { [runId]: _cleared, ...rest } = cancellingByRun;
          void _cleared;
          cancellingByRun = rest;
          cancellingChanged = true;
        }
        // Thread-level session state: slash commands and agent-chosen titles.
        if (event.kind === "commands_update") {
          if (!threadId) continue;
          commandsByThread = { ...commandsByThread, [threadId]: event.payload.commands };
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
          const seenFiles: Set<string> | undefined = applied ?? s.appliedEvents[runId];
          if (!threadId || seenFiles?.has(event.id)) continue;
          applied ??= new Set(seenFiles ?? []);
          applied.add(event.id);
          const existing = filesByThread[threadId] ?? [];
          const index = existing.findIndex((f) => f.path === event.payload.path);
          const change: FileChange = {
            runId,
            path: event.payload.path,
            diff: event.payload.diff,
            added: event.payload.added,
            removed: event.payload.removed,
          };
          const prev = index >= 0 ? existing[index] : undefined;
          if (
            prev &&
            prev.runId === change.runId &&
            prev.diff === change.diff &&
            prev.added === change.added &&
            prev.removed === change.removed
          ) {
            continue;
          }
          filesByThread = {
            ...filesByThread,
            [threadId]:
              index >= 0
                ? existing.map((f, i) => (i === index ? change : f))
                : [...existing, change],
          };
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
        const seen: Set<string> | undefined = applied ?? s.appliedEvents[runId];
        if (seen?.has(event.id)) continue;
        applied ??= new Set(seen ?? []);
        if (isCoveredDelta(view, event)) {
          applied.add(event.id);
          continue;
        }
        view = applyRunEvent(view, event);
        applied.add(event.id);
        viewChanged = true;
        // Keep the run record's status live: run_finished arrives as an event
        // before any threads_get refresh, and the composer reads record status.
        if (event.kind === "run_finished") {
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
          // An unanswered question dies with its run; keeping it would only
          // let the user answer into approval.expired.
          elicitationQueue = elicitationQueue.filter((item) => item.runId !== runId);
          if (activeElicitation?.runId === runId) {
            const [next, ...rest] = elicitationQueue;
            activeElicitation = next ?? null;
            elicitationQueue = rest;
          }
        }
      }
      const viewsByRun = viewChanged ? { ...s.viewsByRun, [runId]: view } : s.viewsByRun;
      // Only an approval appearing/disappearing or a different active
      // elicitation run can change which threads are waiting. Text, command,
      // file and same-run elicitation batches must not scan runs or replace
      // the set (identity is what keeps the sidebar quiet while streaming).
      const approvalChanged =
        Boolean(s.viewsByRun[runId]?.pendingApproval) !== Boolean(view.pendingApproval);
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
      if (
        !viewChanged &&
        !cancellingChanged &&
        filesByThread === s.filesByThread &&
        activeElicitation === s.activeElicitation &&
        elicitationQueue === s.elicitationQueue &&
        commandsByThread === s.commandsByThread &&
        waitingThreadIds === s.waitingThreadIds
      ) {
        return s;
      }
      return {
        runsByThread,
        viewsByRun,
        appliedEvents: applied ? { ...s.appliedEvents, [runId]: applied } : s.appliedEvents,
        commandsByThread,
        filesByThread,
        activeElicitation,
        elicitationQueue,
        waitingThreadIds,
        ...(cancellingChanged ? { cancellingByRun } : {}),
      };
    }),

  receiveRunEvent: (runId, event) => get().receiveRunEventsBatch(runId, [event]),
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
  return undefined;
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
