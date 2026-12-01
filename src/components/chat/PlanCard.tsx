import { useState } from "react";
import { Check, ChevronDown } from "lucide-react";
import { useT } from "../../lib/i18n";
import type { PlanEntry } from "../../lib/types";

function PlanStatusIcon({ status }: { status: PlanEntry["status"] }) {
  if (status === "completed") {
    return (
      <span
        aria-hidden
        className="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded-full border border-success/40 bg-success/15 text-success"
      >
        <Check size={10} strokeWidth={2.5} />
      </span>
    );
  }
  if (status === "in_progress") {
    return (
      <span
        aria-hidden
        className="mt-0.5 grid h-4 w-4 shrink-0 animate-pulse grid-cols-2 place-items-center gap-0.5 p-0.5"
      >
        <span className="h-1 w-1 rounded-full bg-text-primary" />
        <span className="h-1 w-1 rounded-full bg-text-primary/70" />
        <span className="h-1 w-1 rounded-full bg-text-primary/70" />
        <span className="h-1 w-1 rounded-full bg-text-primary" />
      </span>
    );
  }
  return (
    <span
      aria-hidden
      className="mt-0.5 h-4 w-4 shrink-0 rounded-full border border-text-tertiary/60"
    />
  );
}

export function PlanCard({ entries }: { entries: PlanEntry[] }) {
  const t = useT();
  const [collapsed, setCollapsed] = useState(false);
  const completedCount = entries.filter((entry) => entry.status === "completed").length;
  return (
    <div
      data-plan-card
      aria-label={t("chat.plan")}
      className="rounded-(--radius-md) border border-border-subtle bg-surface/65 shadow-xs"
    >
      <button
        type="button"
        aria-expanded={!collapsed}
        onClick={() => setCollapsed((prev) => !prev)}
        className="flex w-full items-center justify-between gap-2 px-3.5 py-2 text-left text-xs text-text-tertiary transition hover:text-text-secondary"
      >
        <span className="font-semibold tracking-wider uppercase">{t("chat.plan")}</span>
        <span className="tnum flex items-center gap-1.5 text-text-tertiary">
          <span>
            {completedCount}/{entries.length}
          </span>
          <ChevronDown
            size={13}
            className={`transition-transform duration-150 ${collapsed ? "-rotate-90" : ""}`}
          />
        </span>
      </button>
      {!collapsed && (
        <ul className="space-y-2 border-t border-border-subtle px-3.5 py-2.5">
          {entries.map((entry, i) => (
            <li key={i} className="flex items-start gap-2.5 text-sm">
              <PlanStatusIcon status={entry.status} />
              <span
                className={
                  entry.status === "completed"
                    ? "text-text-tertiary line-through"
                    : entry.status === "in_progress"
                      ? "font-medium text-text-primary"
                      : "text-text-secondary"
                }
              >
                {entry.content}
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
