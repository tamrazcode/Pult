/**
 * Nonreactive memory kept beside the reactive run store (P1-6).
 *
 * Event-id dedup is per run and never iterated on a live batch: a batch only
 * probes/inserts ids, so 2000 single-event deliveries stay linear. The set is
 * tied to the exact RunView object the store published for the run, so a view
 * injected from outside the store (fixture reset, restored state) starts a
 * fresh replay instead of inheriting ids folded into an older view.
 *
 * Run → thread/instance ownership and the hydrating thread list survive
 * transcript eviction, so a late terminal/file event can still find its thread
 * without keeping the transcript alive.
 */

/** Transcript history kept for this many most recently hydrated/opened threads. */
const RUN_HISTORY_LIMIT = 15;

interface RunOwner {
  threadId: string;
  instanceId: string;
  /** False once the transcript was evicted; late events must not rebuild it. */
  warm: boolean;
}

const appliedByRun = new Map<string, Set<string>>();
/** The published view the run's current dedup set belongs to. */
const activeViewByRun = new Map<string, object>();
const ownerByRun = new Map<string, RunOwner>();
const recentThreadIds: string[] = [];
/** Thread hinted by the transport for a run whose registerRun has not landed. */
const earlyThreadByRun = new Map<string, string>();
/** Threads whose full transcript is already in the reactive store. */
const hydratedThreads = new Set<string>();

/**
 * Dedup set for one run. Reused only when `view` is the view the set was last
 * bound to (the concrete published identity); otherwise the run starts a fresh
 * replay. Never copies or iterates the prior ids.
 */
export function appliedEventsForView(runId: string, view: object | undefined): Set<string> {
  const applied = appliedByRun.get(runId);
  if (applied !== undefined && view !== undefined && activeViewByRun.get(runId) === view) {
    return applied;
  }
  const fresh = new Set<string>();
  appliedByRun.set(runId, fresh);
  if (view === undefined) activeViewByRun.delete(runId);
  else activeViewByRun.set(runId, view);
  return fresh;
}

/** Ties the run's dedup set to the view just published by the store. */
export function bindAppliedView(runId: string, view: object): void {
  activeViewByRun.set(runId, view);
}

/** Explicit reset (new run record / deleted thread). */
export function resetAppliedEvents(runId: string): void {
  appliedByRun.delete(runId);
  activeViewByRun.delete(runId);
}

/** Registers/refreshes ownership; a re-hydrated run becomes warm again. */
export function markRunOwned(runId: string, threadId: string, instanceId: string): void {
  earlyThreadByRun.delete(runId);
  ownerByRun.set(runId, { threadId, instanceId, warm: true });
}

/** Thread from the transport hint, used until the run record is registered. */
export function rememberEarlyRunThread(runId: string, threadId: string): void {
  earlyThreadByRun.set(runId, threadId);
}

export function earlyThreadForRun(runId: string): string | undefined {
  return earlyThreadByRun.get(runId);
}

export function markThreadHydrated(threadId: string): void {
  hydratedThreads.add(threadId);
}

export function isThreadHydrated(threadId: string): boolean {
  return hydratedThreads.has(threadId);
}

export function unmarkThreadHydrated(threadId: string): void {
  hydratedThreads.delete(threadId);
}

export function ownerThreadForRun(runId: string): string | undefined {
  return ownerByRun.get(runId)?.threadId;
}

/** Instance lookup for post-fold side effects of an evicted background run. */
export function instanceIdForRun(runId: string): string | undefined {
  return ownerByRun.get(runId)?.instanceId;
}

export function isRunEvicted(runId: string): boolean {
  const owner = ownerByRun.get(runId);
  return owner !== undefined && !owner.warm;
}

/** Keeps the owner (thread/instance fan-in) but drops the run's heavy replay state. */
export function evictRun(runId: string): void {
  const owner = ownerByRun.get(runId);
  if (owner) owner.warm = false;
  appliedByRun.delete(runId);
  activeViewByRun.delete(runId);
}

/** Explicit thread deletion: forget ownership, dedup and recency for its runs. */
export function forgetThreadRuns(threadId: string): void {
  for (const [runId, owner] of ownerByRun) {
    if (owner.threadId !== threadId) continue;
    ownerByRun.delete(runId);
    appliedByRun.delete(runId);
    activeViewByRun.delete(runId);
  }
  for (const [runId, earlyThreadId] of earlyThreadByRun) {
    if (earlyThreadId === threadId) earlyThreadByRun.delete(runId);
  }
  hydratedThreads.delete(threadId);
}

export function touchRecentThread(threadId: string): void {
  const index = recentThreadIds.indexOf(threadId);
  if (index === 0) return;
  if (index > 0) recentThreadIds.splice(index, 1);
  recentThreadIds.unshift(threadId);
  if (recentThreadIds.length > RUN_HISTORY_LIMIT) recentThreadIds.length = RUN_HISTORY_LIMIT;
}

export function recentThreadIdsList(): readonly string[] {
  return recentThreadIds;
}

export function forgetRecentThread(threadId: string): void {
  const index = recentThreadIds.indexOf(threadId);
  if (index >= 0) recentThreadIds.splice(index, 1);
}
