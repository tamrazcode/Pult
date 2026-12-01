import { useEffect, useState } from "react";
import { Check, Copy, GitBranch, LogIn, RotateCcw, TriangleAlert } from "lucide-react";
import { useRouter } from "@tanstack/react-router";
import { runsDispatch } from "../../lib/ipc";
import { formatTime as formatClock, localizeIpcError, translate, useT } from "../../lib/i18n";
import { loadHistoryImageBytes } from "./userImageSources";
import type { ImageInput, TranscriptImage } from "../../lib/types";
import { useRunsStore } from "../../stores/runs";
import { useThreadsStore } from "../../stores/threads";
import { useSettingsStore } from "../../stores/settings";
import { useDraftsStore } from "../../stores/drafts";
import { useUiStore } from "../../stores/ui";
import { Button } from "../ui/button";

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

/** Immediate optimistic state between send and the first run event. */
export function ThinkingRow() {
  const t = useT();
  return (
    <div className="flex items-center gap-2 py-1 text-sm text-text-tertiary">
      <ThinkingAscii />
      <span className="activity-shimmer">{t("chat.thinking")}…</span>
    </div>
  );
}

/** Live elapsed-time line under a streaming run ("Working for 4s"). */
export function WorkingTimer({ startedAt }: { startedAt: number }) {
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

function formatDuration(startedAt: number, endedAt: number): string {
  const seconds = Math.max(0, Math.floor((endedAt - startedAt) / 1000));
  if (seconds < 60) return `${seconds}s`;
  return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

export { formatDuration };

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
export function MessageActions({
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

export function CrashBanner({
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
export async function retryLastMessage(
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

const STOP_REASON_KEYS: Record<string, string> = {
  end_turn: "chat.stop.endTurn",
  cancelled: "chat.stop.cancelled",
  refusal: "chat.stop.refused",
  max_tokens: "chat.stop.maxTokens",
  max_turn_requests: "chat.stop.maxTurnRequests",
};

export function FinishDivider({ stopReason }: { stopReason: string }) {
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
