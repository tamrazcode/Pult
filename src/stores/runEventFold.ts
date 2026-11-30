import type { AppEvent, PlanEntry } from "../lib/types";
import type {
  AssistantChatItem,
  ChatItem,
  CompactionChatItem,
  RunView,
  ThoughtChatItem,
  ToolChatItem,
  UsageDetail,
} from "./runs";

/**
 * Incremental replacement for the `applyRunEvent` switch: a live batch folds
 * through one fold, so the items array is cloned once and tool/compaction rows
 * are patched through id → index maps instead of one linear scan per event.
 * `push` mirrors the reducer's switch exactly; `finish` returns the original
 * view when every event was a no-op.
 */
export interface RunEventFold {
  push(event: AppEvent): void;
  finish(): RunView;
}

function defined<T>(value: T | null | undefined): T | undefined {
  return value === null || value === undefined ? undefined : value;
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

export function createRunEventFold(
  view: RunView,
  inferPlan?: (title: string, rawInput: unknown) => PlanEntry[] | undefined,
): RunEventFold {
  let current = view;
  let items = view.items;
  let itemsCloned = false;
  let changed = false;

  // Appends never shift indices, so open text rows close directly once the set
  // exists. It is built on the first boundary that must close text, so a plain
  // same-tail delta or metadata event never pays for a history scan.
  let open: Set<number> | null = null;

  // Built from the current items on first use, then kept in sync on append.
  let toolIndices: Map<string, number> | null = null;
  let compactionIndices: Map<string, number> | null = null;

  const writableItems = (): ChatItem[] => {
    if (!itemsCloned) {
      items = items.slice();
      itemsCloned = true;
    }
    return items;
  };

  const commitItems = (): void => {
    current = { ...current, items };
    changed = true;
  };

  const commit = (patch: Partial<RunView>): void => {
    current = { ...current, ...patch };
    changed = true;
  };

  const openIndices = (): Set<number> => {
    if (open) return open;
    const set = new Set<number>();
    for (let index = 0; index < items.length; index += 1) {
      const item = items[index];
      if ((item.type === "assistant" || item.type === "thought") && item.streaming) {
        set.add(index);
      }
    }
    open = set;
    return set;
  };

  const closeOpen = (): void => {
    const indices = openIndices();
    if (indices.size === 0) return;
    const next = writableItems();
    for (const index of indices) {
      const item = next[index];
      if ((item.type === "assistant" || item.type === "thought") && item.streaming) {
        next[index] = { ...item, streaming: false };
      }
    }
    indices.clear();
    commitItems();
  };

  const appendText = (
    type: "assistant" | "thought",
    delta: string,
    ts: number,
    startedAt?: number,
  ): void => {
    const last = items[items.length - 1];
    if (last && last.type === type) {
      const next = writableItems();
      const index = next.length - 1;
      if (type === "thought") {
        const thought = last as ThoughtChatItem;
        next[index] = { ...thought, text: thought.text + delta, endedAt: ts };
      } else {
        const assistant = last as AssistantChatItem;
        next[index] = { ...assistant, text: assistant.text + delta };
      }
      commitItems();
      return;
    }
    closeOpen();
    const next = writableItems();
    next.push(
      type === "assistant"
        ? { type: "assistant", text: delta, streaming: true, ts }
        : {
            type: "thought",
            text: delta,
            streaming: true,
            startedAt: startedAt ?? ts,
            endedAt: ts,
          },
    );
    if (open) open.add(next.length - 1);
    commitItems();
  };

  const toolMap = (): Map<string, number> => {
    if (toolIndices) return toolIndices;
    const map = new Map<string, number>();
    for (let index = 0; index < items.length; index += 1) {
      const item = items[index];
      if (item.type === "tool" && !map.has(item.toolCallId)) {
        map.set(item.toolCallId, index);
      }
    }
    toolIndices = map;
    return map;
  };

  const compactionMap = (): Map<string, number> => {
    if (compactionIndices) return compactionIndices;
    const map = new Map<string, number>();
    for (let index = 0; index < items.length; index += 1) {
      const item = items[index];
      if (item.type === "compaction" && !map.has(item.compactionId)) {
        map.set(item.compactionId, index);
      }
    }
    compactionIndices = map;
    return map;
  };

  const push = (event: AppEvent): void => {
    switch (event.kind) {
      case "user_message":
        writableItems().push({
          type: "user",
          text: event.payload.text,
          images: event.payload.images,
          ts: event.ts,
        });
        commitItems();
        return;

      case "agent_message_delta":
        appendText("assistant", event.payload.delta, event.ts);
        return;

      case "agent_thought_delta":
        appendText("thought", event.payload.delta, event.ts, event.payload.startedAt);
        return;

      case "tool_call": {
        const payload = event.payload;
        const index = toolMap().get(payload.toolCallId);
        const inferred = inferPlan?.(payload.title, payload.rawInput);
        // Without an inferred plan, keep the view's shape rather than adding
        // `plan: undefined` to every tool row.
        const planPatch =
          inferred !== undefined || Object.hasOwn(current, "plan")
            ? { plan: inferred !== undefined ? inferred : current.plan }
            : undefined;
        if (index !== undefined) {
          // Redelivery of the same tool call: patch the existing row.
          const existing = items[index];
          if (existing.type !== "tool") return;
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
          const next = writableItems();
          next[index] = patched;
          current = { ...current, items: next, ...(planPatch ?? {}) };
          changed = true;
          return;
        }
        closeOpen();
        const next = writableItems();
        next.push({
          type: "tool",
          toolCallId: payload.toolCallId,
          title: payload.title,
          kind: payload.kind,
          status: payload.status,
          locations: payload.locations,
          rawInput: defined(payload.rawInput),
          meta: defined(payload.meta),
          ts: event.ts,
        });
        toolMap().set(payload.toolCallId, next.length - 1);
        current = { ...current, items: next, ...(planPatch ?? {}) };
        changed = true;
        return;
      }

      case "tool_call_update": {
        const payload = event.payload;
        const index = toolMap().get(payload.toolCallId);
        if (index === undefined) return; // update without a matching row: nothing to patch
        const existing = items[index];
        if (existing.type !== "tool") return;
        const patched: ToolChatItem = {
          ...existing,
          status: payload.status ?? existing.status,
          content: defined(payload.content) ?? existing.content,
          rawOutput: defined(payload.rawOutput) ?? existing.rawOutput,
          meta: defined(payload.meta) ?? existing.meta,
        };
        const next = writableItems();
        next[index] = patched;
        commitItems();
        return;
      }

      case "plan":
        commit({ plan: event.payload.entries });
        return;

      case "approval_request":
        commit({
          pendingApproval: {
            requestId: event.payload.requestId,
            toolCallId: event.payload.toolCallId ?? null,
            title: event.payload.title,
            options: event.payload.options,
          },
        });
        return;

      case "approval_response": {
        const pending = current.pendingApproval;
        if (!pending || pending.requestId !== event.payload.requestId) {
          // No card was showing: the policy resolved this locally — trace row.
          const optionId = event.payload.optionId;
          if (event.payload.auto && optionId) {
            writableItems().push({ type: "trace", optionId, ts: event.ts });
            commitItems();
          }
          return;
        }
        commit({ pendingApproval: undefined });
        return;
      }

      case "run_finished": {
        closeOpen();
        const suggestedCommit = suggestedCommitFromItems(items);
        const next: RunView = {
          ...current,
          items,
          streaming: false,
          stopReason: event.payload.stopReason,
          pendingApproval: undefined,
        };
        if (suggestedCommit) next.suggestedCommit = suggestedCommit;
        const error = defined(event.payload.error);
        current = error ? { ...next, error } : next;
        changed = true;
        return;
      }

      case "notice":
        writableItems().push({
          type: "notice",
          level: event.payload.level,
          message: event.payload.message,
          ts: event.ts,
        });
        commitItems();
        return;

      case "compaction": {
        const payload = event.payload;
        const compactionId = payload.compactionId ?? "default";
        const index = compactionMap().get(compactionId);
        const existing = index !== undefined ? (items[index] as CompactionChatItem) : undefined;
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
        const next = writableItems();
        if (index !== undefined) {
          next[index] = item;
        } else {
          next.push(item);
          compactionMap().set(compactionId, next.length - 1);
        }
        commitItems();
        return;
      }

      case "mode_change":
        commit({ modeId: event.payload.modeId });
        return;

      case "usage":
        commit({ usage: event.payload.detail as UsageDetail });
        return;

      case "config_options":
        commit({ configOptions: event.payload.options });
        return;

      // Thread-level session state: handled by the store, never in the view.
      case "commands_update":
      case "session_info":
      case "file_changed":
      case "elicitation_request":
        return;
    }
  };

  return { push, finish: () => (changed ? current : view) };
}
