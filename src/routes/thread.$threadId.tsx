import { useEffect, useRef, useState } from "react";
import { createFileRoute } from "@tanstack/react-router";
import { ChatColumn } from "../components/chat/ChatColumn";
import { loadThread } from "../lib/threadLoad";
import { ipcErrorMessage } from "../lib/ipc";
import { useT } from "../lib/i18n";
import { useGitStore } from "../stores/git";
import { isThreadHydrated, touchRecentThread } from "../stores/runHistoryCache";
import { useRunsStore } from "../stores/runs";
import { useThreadsStore } from "../stores/threads";

export const Route = createFileRoute("/thread/$threadId")({ component: ThreadRoute });

function ThreadRoute() {
  const t = useT();
  const { threadId } = Route.useParams();
  const title = useThreadsStore((s) => s.threads.find((t) => t.id === threadId)?.title);
  const hasWarmRuns = useRunsStore((s) => s.runsByThread[threadId] !== undefined);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const latestThreadIdRef = useRef(threadId);
  latestThreadIdRef.current = threadId;

  // Only leaving the route clears the active thread: a cached→cached switch
  // must not bounce activeThreadId through null and remount the panels.
  useEffect(
    () => () => {
      if (useThreadsStore.getState().activeThreadId === latestThreadIdRef.current) {
        useThreadsStore.getState().setActiveThread(null);
      }
    },
    [],
  );

  // Load the transcript once on open; live events (run events, backend
  // runs, queue updates) fan in globally via lib/runEvents and the stores
  // keep every thread current, whichever route is mounted. A failed load is
  // a visible state with Retry — not an empty chat. A cached transcript renders
  // straight from the store: no IPC, no Loading flash.
  useEffect(() => {
    let cancelled = false;
    useThreadsStore.getState().setActiveThread(threadId);
    setError(null);
    const hasWarm = useRunsStore.getState().runsByThread[threadId] !== undefined;
    const alreadyHydrated = isThreadHydrated(threadId);
    if (attempt === 0 && hasWarm && alreadyHydrated) {
      touchRecentThread(threadId);
      setLoading(false);
      return () => {
        cancelled = true;
      };
    }
    if (!hasWarm || attempt > 0) setLoading(true);
    const gitState = useGitStore.getState().byThread[threadId];
    if (!gitState || (!gitState.diff && !gitState.notRepo && !gitState.loading)) {
      void useGitStore.getState().refresh(threadId);
    }
    void loadThread(threadId, () => cancelled)
      .catch((err) => {
        if (!cancelled) setError(ipcErrorMessage(err));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [threadId, attempt]);

  if (error) {
    return (
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
        <p className="text-sm text-text-secondary">{t("chat.historyLoadFailed")}</p>
        <p className="max-w-md text-xs break-words text-text-tertiary">{error}</p>
        <button
          type="button"
          onClick={() => setAttempt((value) => value + 1)}
          className="rounded-(--radius-sm) border border-border-subtle px-3 py-1 text-xs text-text-secondary transition hover:bg-hover"
        >
          {t("common.retry")}
        </button>
      </div>
    );
  }

  if (loading && (!hasWarmRuns || attempt > 0)) {
    return (
      <div className="flex min-h-0 flex-1 items-center justify-center text-xs text-text-tertiary">
        {t("common.loading")}
      </div>
    );
  }

  return (
    <ChatColumn
      key={threadId}
      threadId={threadId}
      title={title ?? `Thread ${threadId.slice(0, 8)}`}
    />
  );
}
