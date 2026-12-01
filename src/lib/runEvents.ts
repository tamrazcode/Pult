import {
  onAgentCaps,
  onElicitationRequest,
  onPtyExit,
  onPtyOutput,
  onQueueError,
  onQueueUpdate,
  onRunCancelling,
  onRunEvent,
  onRunEvents,
  onRunStarted,
  onSubagentFinished,
  onSubagentSpawned,
  onSubagentUpdated,
  runsPendingElicitations,
} from "./ipc";
import { isTauri } from "./tauri";
import { scheduleGitRefresh } from "../stores/git";
import { useRunsStore } from "../stores/runs";
import type { ElicitationSurface } from "../stores/runs";
import { instanceIdForRun as cachedInstanceIdForRun } from "../stores/runHistoryCache";
import { useTerminalsStore } from "../stores/terminals";
import { useThreadsStore } from "../stores/threads";
import { useUiStore } from "../stores/ui";
import { useSubagentsStore } from "../stores/subagents";
import type { AppEvent } from "./types";
import { translate } from "./i18n";
import { notifyRunFinished } from "./notifications";

let unlisten: (() => void)[] | null = null;

/**
 * After the event fan-in is (re)registered, re-read the authoritative state so
 * anything missed while no listener was attached is projected again.
 */
export async function resyncLiveState(): Promise<void> {
  // A question surfaced while no listener was attached is still pending in
  // the runtime; restore it before re-reading the thread projections.
  const pending = await runsPendingElicitations().catch(() => []);
  for (const request of pending) {
    const surface: ElicitationSurface = {
      runId: request.runId,
      requestId: request.requestId,
      message: request.message,
      detail: (request.detail ?? {}) as Record<string, unknown>,
    };
    useRunsStore.getState().setElicitation(surface);
  }
  await useThreadsStore
    .getState()
    .loadThreads()
    .catch(() => undefined);
  const active = useThreadsStore.getState().activeThreadId;
  if (!active) return;
  const { loadThread } = await import("./threadLoad");
  await loadThread(active).catch(() => undefined);
}

/** Post-fold side effects, shared by single and batched event deliveries. */
function afterRunEvents(runId: string, events: AppEvent[], threadIdHint?: string | null): void {
  // A terminal event can outrun runs_dispatch/registerRun; the transport's
  // threadId keeps unread badges, notifications and git refresh working.
  const threadId = useRunsStore.getState().runThreadId(runId) ?? threadIdHint ?? null;
  let refreshGit = false;
  for (const event of events) {
    // Capability changes arrive as a targeted event; patch the cached
    // instance in memory instead of re-listing every provider.
    if (event.kind === "config_options") {
      const instanceId = instanceIdForRun(runId);
      if (instanceId) {
        useUiStore.getState().patchInstance(instanceId, {
          configOptions: event.payload.options,
        });
      }
    }
    if (event.kind === "file_changed" || event.kind === "run_finished") {
      refreshGit = true;
    }
    if (event.kind === "run_finished") {
      const thread = useThreadsStore.getState().threads.find((item) => item.id === threadId);
      // A child run is progress inside the parent card: no unread badge or OS
      // notification, even when its thread happens to be open.
      if (!thread?.parentThreadId) {
        if (threadId && useThreadsStore.getState().activeThreadId !== threadId) {
          useThreadsStore.getState().markUnread(threadId, true);
        }
        const title = thread?.title || translate("sidebar.untitled");
        const kind =
          event.payload.stopReason === "failed" || event.payload.error
            ? "error"
            : event.payload.stopReason === "cancelled"
              ? "cancelled"
              : "done";
        notifyRunFinished(
          kind,
          translate(`notifications.${kind}Title`),
          translate(`notifications.${kind}Body`, { title }),
        );
      }
    }
  }
  // Diff panel freshness: every write re-projects the git diff (debounced).
  if (refreshGit && threadId) scheduleGitRefresh(threadId);
}

function instanceIdForRun(runId: string): string | null {
  for (const runs of Object.values(useRunsStore.getState().runsByThread)) {
    const run = runs.find((candidate) => candidate.id === runId);
    if (run) return run.instanceId;
  }
  // The background run's transcript may already be evicted; ownership keeps
  // the last provider options patchable without resurrecting history.
  return cachedInstanceIdForRun(runId) ?? null;
}

/**
 * Global event fan-in (§4.2): run events, backend-created runs, and queue
 * updates feed the stores once per session, independent of which route is
 * mounted. The timeline renders whatever thread is open.
 */
export async function ensureRunEventSubscriptions(): Promise<void> {
  if (!isTauri() || unlisten) return;
  const offRun = await onRunEvent(({ runId, threadId, event }) => {
    useRunsStore.getState().receiveRunEvent(runId, event, threadId);
    afterRunEvents(runId, [event], threadId);
  });
  const offRunBatch = await onRunEvents(({ runId, threadId, events }) => {
    useRunsStore.getState().receiveRunEventsBatch(runId, events, threadId);
    afterRunEvents(runId, events, threadId);
  });
  const offCaps = await onAgentCaps((caps) => {
    useUiStore.getState().patchInstance(caps.instanceId, {
      promptImage: caps.promptImage,
      loadSession: caps.loadSession,
      steeringSupported: caps.steeringSupported,
      modes: caps.modes,
      configOptions: caps.configOptions,
      authMethods: caps.authMethods,
      authHint: caps.authHint,
    });
  });
  const offStarted = await onRunStarted((run) => {
    useRunsStore.getState().registerRun(run);
  });
  const offCancelling = await onRunCancelling((runId) => {
    useRunsStore.getState().markCancelling(runId);
  });
  const offQueue = await onQueueUpdate(({ threadId, items }) => {
    useRunsStore.getState().setQueue(threadId, items);
  });
  const offQueueError = await onQueueError(({ message }) => {
    // The row stays queued; the composer's Retry sends it again by id.
    useUiStore.getState().setGlobalError({
      kind: "protocol",
      message: translate("composer.queue.failed", { message }),
    });
  });
  const offSubagentSpawned = await onSubagentSpawned((payload) => {
    useSubagentsStore.getState().applySpawned(payload);
    // The child thread exists only in the backend until it is opened; keep
    // the sidebar store honest without waiting for a reload.
    void useThreadsStore.getState().loadThreads();
  });
  const offSubagentFinished = await onSubagentFinished((payload) => {
    useSubagentsStore.getState().applyFinished(payload);
  });
  const offSubagentUpdated = await onSubagentUpdated((payload) => {
    useSubagentsStore.getState().applyUpdated(payload);
  });
  const offElicitation = await onElicitationRequest(({ runId, requestId, message, detail }) => {
    const surface: ElicitationSurface = {
      runId,
      requestId,
      message,
      detail: (detail ?? {}) as Record<string, unknown>,
    };
    useRunsStore.getState().setElicitation(surface);
  });
  // PTY terminal streams (M5): decoded chunks feed the xterm panes (or the
  // store's backfill while no pane is attached).
  const offPtyOutput = await onPtyOutput((payload) => {
    useTerminalsStore.getState().pushChunk(payload);
  });
  const offPtyExit = await onPtyExit(({ terminalId, threadId, exitCode }) => {
    useTerminalsStore.getState().markExit(terminalId, exitCode, threadId);
  });
  unlisten = [
    offRun,
    offRunBatch,
    offCaps,
    offStarted,
    offCancelling,
    offQueue,
    offQueueError,
    offSubagentSpawned,
    offSubagentFinished,
    offSubagentUpdated,
    offElicitation,
    offPtyOutput,
    offPtyExit,
  ];
}
