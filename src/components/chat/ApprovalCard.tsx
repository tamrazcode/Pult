import { useState } from "react";
import { runsRespondPermission } from "../../lib/ipc";
import { useT } from "../../lib/i18n";
import { useRunsStore, type ApprovalRequest } from "../../stores/runs";
import { useThreadsStore } from "../../stores/threads";
import { useUiStore } from "../../stores/ui";
import { Button } from "../ui/button";

/** Keyboard hint per option kind: A allow once, S always, D decline. */
export function keyHint(kind: string): string | null {
  if (kind === "allow_once") return "A";
  if (kind === "allow_always") return "S";
  if (kind.startsWith("reject")) return "D";
  return null;
}

export function ApprovalCard({ runId, approval }: { runId: string; approval: ApprovalRequest }) {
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
