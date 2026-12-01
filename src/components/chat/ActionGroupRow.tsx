import { memo, useEffect, useState } from "react";
import type { ReactNode } from "react";
import {
  ArrowRightLeft,
  Brain,
  ChevronRight,
  Eye,
  Globe,
  Pencil,
  Search,
  ShieldCheck,
  SquareTerminal,
  ToggleLeft,
  Trash2,
  Wrench,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";
import { readImageDataUrl } from "../../lib/ipc";
import { plural, translate, useT } from "../../lib/i18n";
import type { ChatItem, ThoughtChatItem, ToolChatItem } from "../../stores/runs";
import type { TimelineRow } from "../../stores/threadTimeline";
import { useSettingsStore } from "../../stores/settings";
import { useUiStore } from "../../stores/ui";
import {
  deriveToolTitle,
  normalizeToolKind,
  numberedExcerpt,
  thoughtPreview,
  toolCommand,
  toolLineRange,
  toolOutputText,
  toolPath,
  toolQuery,
} from "../../lib/toolDetails";
import { ThinkingAscii, formatDuration } from "./TurnFooter";

type TimelineEntry = Pick<TimelineRow, "key" | "item">;

const TOOL_ICONS: Record<string, LucideIcon> = {
  read: Eye,
  edit: Pencil,
  delete: Trash2,
  move: ArrowRightLeft,
  search: Search,
  execute: SquareTerminal,
  think: Brain,
  fetch: Globe,
  switch_mode: ToggleLeft,
  other: Wrench,
};

function toolIcon(kind: string): LucideIcon {
  return TOOL_ICONS[kind] ?? Wrench;
}

export function isActionItem(item: ChatItem): boolean {
  return item.type === "tool" || item.type === "thought" || item.type === "trace";
}

/** Reads and searches are exploration; quiet mode folds them away. */
function isExploreTool(item: ChatItem): boolean {
  if (item.type !== "tool") return false;
  const kind = normalizeToolKind(item);
  return kind === "read" || kind === "search";
}

function summarizeActionGroup(items: ChatItem[]): string {
  let files = 0;
  let commands = 0;
  let reads = 0;
  let searches = 0;
  let other = 0;
  let thoughts = 0;
  for (const item of items) {
    if (item.type === "thought") {
      thoughts += 1;
      continue;
    }
    if (item.type !== "tool") continue;
    switch (normalizeToolKind(item)) {
      case "edit":
      case "delete":
      case "move":
        files += 1;
        break;
      case "execute":
        commands += 1;
        break;
      case "read":
        reads += 1;
        break;
      case "search":
        searches += 1;
        break;
      default:
        other += 1;
    }
  }
  const parts: string[] = [];
  if (commands > 0) parts.push(plural("chat.tool.ranCommands", commands));
  if (files > 0) parts.push(plural("chat.tool.changedFiles", files));
  if (reads > 0) parts.push(plural("chat.tool.readFiles", reads));
  if (searches > 0) parts.push(plural("chat.tool.searchedTimes", searches));
  if (other > 0) parts.push(plural("chat.tool.otherActions", other));
  if (parts.length === 0) {
    return thoughts > 0
      ? plural("chat.tool.thoughtTimes", thoughts)
      : translate("chat.tool.actions");
  }
  const summary =
    parts.length === 1
      ? parts[0]
      : `${parts.slice(0, -1).join(", ")} ${translate("chat.list.and")} ${parts[parts.length - 1]}`;
  return summary.charAt(0).toUpperCase() + summary.slice(1);
}

/** One tool payload cannot monopolize the DOM; the Raw toggle shows the rest. */
const MAX_DETAIL_CHARS = 12_000;

const clipDetail = (text: string): string =>
  text.length > MAX_DETAIL_CHARS ? `${text.slice(0, MAX_DETAIL_CHARS)}\n…` : text;

export function ActionGroupRow({
  entries,
  streaming,
  threadId,
}: {
  entries: TimelineEntry[];
  streaming?: boolean;
  threadId: string;
}) {
  const t = useT();
  const items = entries.map((entry) => entry.item);
  const last = items[items.length - 1];
  const activeItem = [...items]
    .reverse()
    .find(
      (item) =>
        (item.type === "tool" && (item.status === "pending" || item.status === "in_progress")) ||
        (item.type === "thought" && item.streaming),
    );
  const active = activeItem !== undefined;
  // The run-level spinner and clock live in WorkingTimer; this row spins only
  // while one of its own items is live.
  const spinning = active;
  // A manual open survives individual completions and folds only with the run.
  const runActive = Boolean(streaming) || active;
  const verbosity = useSettingsStore((s) => s.transcriptVerbosity);
  const quiet = verbosity === "quiet";
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (!runActive) setOpen(false);
  }, [runActive]);
  const allExplore = items.length > 0 && items.every(isExploreTool);
  let label: string;
  if (activeItem?.type === "thought") {
    label = thoughtPreview(activeItem.text) ?? t("chat.thinking");
  } else if (activeItem?.type === "tool") {
    label = deriveToolTitle(activeItem, "present");
  } else if (quiet && !runActive && allExplore) {
    label = plural("chat.quietSummary", items.length);
  } else if (items.length === 1 && last.type === "thought") {
    label = thoughtPreview(last.text) ?? summarizeActionGroup(items);
  } else if (items.length === 1 && last.type === "trace") {
    label = t("chat.trace.autoAllowed", { optionId: last.optionId });
  } else {
    label = summarizeActionGroup(items);
  }

  const SingleIcon =
    last.type === "tool"
      ? toolIcon(normalizeToolKind(last))
      : last.type === "thought"
        ? Brain
        : ShieldCheck;
  const Icon = items.length > 1 ? Eye : SingleIcon;

  return (
    <div>
      <button
        type="button"
        onClick={() => setOpen((value) => !value)}
        aria-expanded={open}
        className="flex w-full items-center gap-2 py-0.5 text-left"
      >
        {spinning ? <ThinkingAscii /> : <Icon size={13} className="shrink-0 text-text-secondary" />}
        <span
          className={`min-w-0 flex-1 truncate text-sm ${
            spinning ? "activity-shimmer" : "text-text-secondary"
          }`}
        >
          {label}
        </span>
        <ChevronRight
          size={12}
          className={`shrink-0 text-text-tertiary transition-transform ${open ? "rotate-90" : ""}`}
        />
      </button>
      {open && (
        <div className="space-y-2 py-1 pl-5">
          {quiet
            ? quietActionRows(entries, threadId)
            : entries.map((entry) => actionDetailRow(entry, threadId))}
        </div>
      )}
    </div>
  );
}

function actionDetailRow(entry: TimelineEntry, threadId: string): ReactNode {
  return entry.item.type === "tool" ? (
    <ActionDetail key={entry.key} item={entry.item} threadId={threadId} />
  ) : entry.item.type === "thought" ? (
    <ThoughtDetail key={entry.key} item={entry.item} />
  ) : entry.item.type === "trace" ? (
    <TraceRow key={entry.key} optionId={entry.item.optionId} />
  ) : null;
}

/**
 * Quiet transcript: consecutive reads/searches collapse into one compact
 * sub-row; edits, commands, thoughts and traces stay directly visible.
 */
function quietActionRows(entries: TimelineEntry[], threadId: string): ReactNode[] {
  const rows: ReactNode[] = [];
  for (let index = 0; index < entries.length; index += 1) {
    const entry = entries[index];
    if (!isExploreTool(entry.item)) {
      rows.push(actionDetailRow(entry, threadId));
      continue;
    }
    let end = index + 1;
    while (end < entries.length && isExploreTool(entries[end].item)) end += 1;
    const group = entries.slice(index, end);
    if (group.length > 1)
      rows.push(<QuietExploreGroup key={group[0].key} entries={group} threadId={threadId} />);
    else rows.push(actionDetailRow(entry, threadId));
    index = end - 1;
  }
  return rows;
}

function QuietExploreGroup({ entries, threadId }: { entries: TimelineEntry[]; threadId: string }) {
  const [open, setOpen] = useState(false);
  let reads = 0;
  for (const entry of entries) {
    if (entry.item.type === "tool" && normalizeToolKind(entry.item) === "read") reads += 1;
  }
  const searches = entries.length - reads;
  const parts: string[] = [];
  if (reads > 0) parts.push(plural("chat.quietSummary.read", reads));
  if (searches > 0) parts.push(plural("chat.quietSummary.search", searches));
  return (
    <div>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="flex min-h-6 w-full items-center gap-1.5 text-left text-xs text-text-tertiary"
      >
        <ChevronRight
          size={12}
          className={`shrink-0 text-text-tertiary transition-transform ${open ? "rotate-90" : ""}`}
        />
        <span className="min-w-0 flex-1 truncate">{parts.join(" · ")}</span>
      </button>
      {open && (
        <div className="space-y-2 py-1 pl-5">
          {entries.map((entry) => actionDetailRow(entry, threadId))}
        </div>
      )}
    </div>
  );
}

function ThoughtDetail({ item }: { item: ThoughtChatItem }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const hasText = item.text.trim().length > 0;
  const preview = thoughtPreview(item.text);
  const duration = formatDuration(item.startedAt, item.endedAt);
  const label = preview
    ? t("chat.thoughtPreviewWithDuration", { preview, duration })
    : t("chat.thoughtFor", { duration });
  return (
    <div className="py-0.5">
      {hasText ? (
        <button
          type="button"
          onClick={() => setExpanded((value) => !value)}
          aria-expanded={expanded}
          className="flex w-full items-center gap-1.5 text-left text-xs text-text-tertiary"
        >
          <ChevronRight
            size={11}
            className={`shrink-0 transition-transform ${expanded ? "rotate-90" : ""}`}
          />
          <Brain size={11} className="shrink-0" />
          {label}
        </button>
      ) : (
        <div className="flex items-center gap-1.5 text-xs text-text-tertiary">
          <Brain size={11} className="shrink-0" />
          {label}
        </div>
      )}
      {hasText && expanded && (
        <p className="mt-0.5 pl-4 text-sm whitespace-pre-wrap text-text-tertiary italic">
          {item.text}
        </p>
      )}
    </div>
  );
}

const DIFF_KINDS = new Set(["edit", "write", "move", "delete"]);

const ActionDetail = memo(function ActionDetail({
  item,
  threadId,
}: {
  item: ToolChatItem;
  threadId: string;
}) {
  const t = useT();
  const [raw, setRaw] = useState(false);
  const kind = normalizeToolKind(item);
  const Icon = toolIcon(kind);
  const path = toolPath(item);
  const range = toolLineRange(item);
  const output = clipDetail(toolOutputText(item));
  const image = findImageCandidate(item.rawOutput ?? item.content ?? item.rawInput);
  const excerpt = kind === "read" && output ? numberedExcerpt(output, range?.start ?? 1) : null;
  const canDiff = DIFF_KINDS.has(kind) && path !== null;
  const title = deriveToolTitle(
    item,
    item.status === "in_progress" || item.status === "pending" ? "present" : "past",
  );
  const command = kind === "execute" ? toolCommand(item) : null;
  const query = kind === "search" ? toolQuery(item) : null;
  const hasRaw =
    item.rawInput !== undefined || item.rawOutput !== undefined || item.content !== undefined;
  const hasDetails = Boolean(
    (command && command !== title) ||
    (query && query !== title) ||
    excerpt ||
    output ||
    image ||
    hasRaw,
  );
  const [expanded, setExpanded] = useState(false);

  return (
    <div className="py-0.5">
      <div className="flex items-center gap-1.5 text-sm text-text-secondary">
        {hasDetails ? (
          <button
            type="button"
            onClick={() => setExpanded((value) => !value)}
            aria-expanded={expanded}
            className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
          >
            <ChevronRight
              size={11}
              className={`shrink-0 text-text-tertiary transition-transform ${
                expanded ? "rotate-90" : ""
              }`}
            />
            <Icon size={12} className="shrink-0 text-text-tertiary" />
            <span className="min-w-0 truncate">{title}</span>
            {range && (
              <span className="shrink-0 text-xs text-text-tertiary">
                {range.start}–{range.end}
              </span>
            )}
          </button>
        ) : (
          <div className="flex min-w-0 flex-1 items-center gap-1.5">
            <Icon size={12} className="shrink-0 text-text-tertiary" />
            <span className="min-w-0 truncate">{title}</span>
            {range && (
              <span className="shrink-0 text-xs text-text-tertiary">
                {range.start}–{range.end}
              </span>
            )}
          </div>
        )}
        {item.status === "failed" && (
          <span data-status-dot="failed" className="h-1.5 w-1.5 shrink-0 rounded-full bg-danger" />
        )}
        {canDiff && (
          <button
            type="button"
            onClick={() => useUiStore.getState().setRightPanelTab("diff")}
            className="ml-auto shrink-0 rounded-(--radius-sm) border border-border-subtle px-1.5 py-0.5 text-xs text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
          >
            {t("chat.action.openDiff")}
          </button>
        )}
      </div>
      {hasDetails && expanded && (
        <div>
          {command && command !== title && (
            <pre className="mt-1 overflow-x-auto rounded-(--radius-sm) bg-code-bg px-2 py-1 font-mono text-xs text-text-secondary">
              $ {command}
            </pre>
          )}
          {query && query !== title && (
            <div className="mt-1 font-mono text-xs text-text-tertiary">{query}</div>
          )}
          {excerpt ? (
            <div className="mt-1 max-h-64 overflow-auto rounded-(--radius-sm) bg-code-bg py-1 font-mono text-xs">
              {excerpt.lines.map((line) => (
                <div key={line.n} className="flex px-2">
                  <span className="w-10 shrink-0 pr-2 text-right text-text-tertiary/70 select-none">
                    {line.n}
                  </span>
                  <span className="whitespace-pre text-text-secondary">{line.text}</span>
                </div>
              ))}
              {excerpt.truncated > 0 && (
                <div className="px-2 pl-12 text-text-tertiary">
                  {plural("chat.action.moreLines", excerpt.truncated)}
                </div>
              )}
            </div>
          ) : output ? (
            <pre className="mt-1 max-h-48 overflow-auto rounded-(--radius-sm) bg-code-bg px-2 py-1 font-mono text-xs whitespace-pre-wrap text-text-secondary">
              {output}
            </pre>
          ) : null}
          {image && (
            <div className="mt-1">
              <ToolImage candidate={image} threadId={threadId} />
            </div>
          )}
          {hasRaw && (
            <button
              type="button"
              onClick={() => setRaw((value) => !value)}
              aria-expanded={raw}
              className="mt-1 text-xs text-text-tertiary transition hover:text-text-secondary"
            >
              {t("chat.tool.raw")}
            </button>
          )}
          {raw && (
            <pre className="mt-1 overflow-x-auto font-mono text-xs whitespace-pre-wrap text-text-tertiary">
              {clipDetail(
                JSON.stringify(
                  { input: item.rawInput, output: item.rawOutput ?? item.content },
                  null,
                  2,
                ),
              )}
            </pre>
          )}
        </div>
      )}
    </div>
  );
});

/** Policy trace row: the mode auto-resolved a permission (never silent). */
export function TraceRow({ optionId }: { optionId: string }) {
  const t = useT();
  return (
    <div className="flex items-center gap-2 py-0.5 text-xs text-text-tertiary">
      <ShieldCheck size={11} className="shrink-0" />
      <span>{t("chat.trace.autoAllowed", { optionId })}</span>
    </div>
  );
}

interface ImageCandidate {
  dataUrl?: string;
  path?: string;
}

/** Finds an inline/base64/path image anywhere in a tool payload (imagegen). */
function findImageCandidate(value: unknown, depth = 0): ImageCandidate | null {
  if (depth > 4 || value === null || value === undefined) return null;
  if (typeof value === "string") {
    const dataUrl = value.match(/data:image\/[a-z0-9.+-]+;base64,[A-Za-z0-9+/=]+/i);
    if (dataUrl) return { dataUrl: dataUrl[0] };
    const path =
      value.match(/[A-Za-z]:\\[^\n"']+?\.(?:png|jpe?g|webp|gif)/i) ??
      value.match(/\/[^\s"']+?\.(?:png|jpe?g|webp|gif)/i);
    if (path) return { path: path[0] };
    return null;
  }
  if (Array.isArray(value)) {
    for (const entry of value) {
      const found = findImageCandidate(entry, depth + 1);
      if (found) return found;
    }
    return null;
  }
  if (typeof value === "object") {
    const record = value as Record<string, unknown>;
    if (
      typeof record.mimeType === "string" &&
      record.mimeType.startsWith("image/") &&
      typeof record.data === "string"
    ) {
      return { dataUrl: `data:${record.mimeType};base64,${record.data}` };
    }
    for (const key of ["image", "images", "content", "result", "output", "path", "file", "url"]) {
      const found = findImageCandidate(record[key], depth + 1);
      if (found) return found;
    }
  }
  return null;
}

function ToolImage({ candidate, threadId }: { candidate: ImageCandidate; threadId: string }) {
  const t = useT();
  const tooLarge = (value: string) => value.length > 2_500_000;
  const inline = candidate.dataUrl && !tooLarge(candidate.dataUrl) ? candidate.dataUrl : null;
  const [src, setSrc] = useState<string | null>(inline);
  const [failed, setFailed] = useState(false);
  // The thread id scopes the workspace root the backend may read from, so a
  // path or thread change must drop the previous image and load again.
  useEffect(() => {
    setSrc(inline);
    setFailed(false);
    if (inline || !candidate.path) return;
    let cancelled = false;
    readImageDataUrl(candidate.path, threadId)
      .then((url) => {
        if (!cancelled) {
          if (tooLarge(url)) setFailed(true);
          else setSrc(url);
        }
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- inline is derived from the two deps
  }, [candidate.path, candidate.dataUrl, threadId]);
  if (candidate.dataUrl && tooLarge(candidate.dataUrl)) {
    return <span className="text-xs text-text-tertiary">{t("chat.imageTooLarge")}</span>;
  }
  if (failed) return null;
  if (!src) return <span className="text-xs text-text-tertiary">{t("chat.loadingImage")}</span>;
  return (
    <button
      type="button"
      aria-label={t("chat.openImage")}
      title={t("chat.agentGeneratedImage")}
      onClick={() => useUiStore.getState().openImagePreview(src, t("chat.agentGenerated"))}
      className="cursor-zoom-in"
    >
      <img
        src={src}
        alt={t("chat.agentGenerated")}
        className="max-h-64 rounded-(--radius-md) border border-border-subtle"
      />
    </button>
  );
}

export { formatDuration };
