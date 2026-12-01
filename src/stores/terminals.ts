import { create } from "zustand";
import type { PtyInfo, PtyOutputPayload } from "../lib/types";

export interface PtyTerminal {
  terminalId: string;
  title: string;
  exit: number | null;
}

type DataListener = (data: string) => void;

interface TerminalsState {
  byThread: Record<string, PtyTerminal[]>;
  /** threadId → id of the terminal shown in the pane. */
  activeByThread: Record<string, string | null>;
  /**
   * Decoded output chunks that arrived before a pane subscribed (or while
   * it was unmounted) — replayed to the xterm on attach, then dropped.
   */
  backfill: Record<string, string[]>;
  pushChunk: (payload: PtyOutputPayload) => void;
  consumeBackfill: (terminalId: string) => string[];
  markExit: (terminalId: string, exitCode: number | null, threadId?: string) => void;
  setList: (threadId: string, list: PtyInfo[]) => void;
  addTerminal: (threadId: string, terminal: PtyTerminal) => void;
  removeTerminal: (threadId: string, terminalId: string) => void;
  setActive: (threadId: string, terminalId: string | null) => void;
  subscribeData: (terminalId: string, listener: DataListener) => () => void;
  /** Drops a deleted thread's terminals, buffered output and live subscribers. */
  clearThread: (threadId: string) => void;
}

/** Live data subscribers — xterm panes register per terminal id. */
const dataListeners = new Map<string, Set<DataListener>>();

/** One decoder per terminal: a UTF-8 codepoint can straddle two chunks. */
const decoders = new Map<string, TextDecoder>();

/**
 * Exits that arrived before the create response did. Bounded so a terminal
 * never surfaced by the backend cannot grow this without limit.
 */
const pendingExits = new Map<string, { threadId: string | null; exit: number }>();
const MAX_PENDING_EXITS = 64;

function setPendingExit(terminalId: string, exit: number, threadId: string | null) {
  if (pendingExits.size >= MAX_PENDING_EXITS) {
    const oldest = pendingExits.keys().next().value;
    if (oldest !== undefined) pendingExits.delete(oldest);
  }
  pendingExits.set(terminalId, { threadId, exit });
}

function decodeChunk(terminalId: string, b64: string): string {
  let decoder = decoders.get(terminalId);
  if (!decoder) {
    decoder = new TextDecoder("utf-8", { fatal: false });
    decoders.set(terminalId, decoder);
  }
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  return decoder.decode(bytes, { stream: true });
}

export const useTerminalsStore = create<TerminalsState>((set, get) => ({
  byThread: {},
  activeByThread: {},
  backfill: {},

  pushChunk: (payload) => {
    const text = decodeChunk(payload.terminalId, payload.data);
    // A split codepoint is buffered inside the decoder; nothing to deliver yet.
    if (text === "") return;
    const listeners = dataListeners.get(payload.terminalId);
    if (listeners && listeners.size > 0) {
      for (const listener of listeners) listener(text);
      return;
    }
    // No live pane: keep for backfill (cap ~512 KiB per terminal).
    set((s) => {
      const chunks = [...(s.backfill[payload.terminalId] ?? []), text];
      let size = chunks.reduce((acc, c) => acc + c.length, 0);
      while (size > 512 * 1024 && chunks.length > 1) {
        size -= (chunks.shift() ?? "").length;
      }
      return { backfill: { ...s.backfill, [payload.terminalId]: chunks } };
    });
  },

  consumeBackfill: (terminalId) => {
    const chunks = get().backfill[terminalId];
    if (!chunks || chunks.length === 0) return [];
    set((s) => ({ backfill: { ...s.backfill, [terminalId]: [] } }));
    return chunks;
  },

  markExit: (terminalId, exitCode, threadId) => {
    const exit = exitCode ?? -1;
    // The exit event names its thread: only that list needs scanning.
    const lists = threadId ? [get().byThread[threadId] ?? []] : Object.values(get().byThread);
    const known = lists.some((list) => list.some((t) => t.terminalId === terminalId));
    if (!known) {
      // The create response may still be in flight: keep the exit for it.
      setPendingExit(terminalId, exit, threadId ?? null);
      return;
    }
    set((s) => ({
      byThread: Object.fromEntries(
        Object.entries(s.byThread).map(([threadId, list]) => [
          threadId,
          list.map((t) => (t.terminalId === terminalId ? { ...t, exit: t.exit ?? exit } : t)),
        ]),
      ),
    }));
  },

  setList: (threadId, list) =>
    set((s) => {
      const knownExits = new Map((s.byThread[threadId] ?? []).map((t) => [t.terminalId, t.exit]));
      return {
        byThread: {
          ...s.byThread,
          [threadId]: list.map((t) => {
            const pending = pendingExits.get(t.terminalId);
            pendingExits.delete(t.terminalId);
            return {
              terminalId: t.terminalId,
              title: t.title,
              // A stale list reports null for a terminal we saw exit already.
              exit: t.exit ?? knownExits.get(t.terminalId) ?? pending?.exit ?? null,
            };
          }),
        },
        activeByThread: s.activeByThread[threadId]
          ? s.activeByThread
          : { ...s.activeByThread, [threadId]: list[0]?.terminalId ?? null },
      };
    }),

  addTerminal: (threadId, terminal) => {
    const pending = pendingExits.get(terminal.terminalId);
    pendingExits.delete(terminal.terminalId);
    set((s) => {
      const list = s.byThread[threadId] ?? [];
      const existing = list.find((t) => t.terminalId === terminal.terminalId);
      // A list may already hold this id (it arrived before the create
      // response): replace it and keep the exit already observed for it.
      const entry = {
        ...terminal,
        exit: terminal.exit ?? existing?.exit ?? pending?.exit ?? null,
      };
      return {
        byThread: {
          ...s.byThread,
          [threadId]: existing
            ? list.map((t) => (t.terminalId === entry.terminalId ? entry : t))
            : [...list, entry],
        },
        activeByThread: { ...s.activeByThread, [threadId]: entry.terminalId },
      };
    });
  },

  removeTerminal: (threadId, terminalId) =>
    set((s) => {
      decoders.delete(terminalId);
      pendingExits.delete(terminalId);
      const list = (s.byThread[threadId] ?? []).filter((t) => t.terminalId !== terminalId);
      const active =
        s.activeByThread[threadId] === terminalId
          ? (list[list.length - 1]?.terminalId ?? null)
          : s.activeByThread[threadId];
      const { [terminalId]: _dropped, ...backfill } = s.backfill;
      void _dropped;
      return {
        byThread: { ...s.byThread, [threadId]: list },
        activeByThread: { ...s.activeByThread, [threadId]: active },
        backfill,
      };
    }),

  setActive: (threadId, terminalId) =>
    set((s) => ({
      activeByThread: { ...s.activeByThread, [threadId]: terminalId },
    })),

  subscribeData: (terminalId, listener) => {
    let listeners = dataListeners.get(terminalId);
    if (!listeners) {
      listeners = new Set();
      dataListeners.set(terminalId, listeners);
    }
    listeners.add(listener);
    return () => {
      listeners!.delete(listener);
      if (listeners!.size === 0) dataListeners.delete(terminalId);
    };
  },

  clearThread: (threadId) =>
    set((s) => {
      const terminals = s.byThread[threadId] ?? [];
      const backfill = { ...s.backfill };
      for (const terminal of terminals) {
        decoders.delete(terminal.terminalId);
        dataListeners.delete(terminal.terminalId);
        pendingExits.delete(terminal.terminalId);
        delete backfill[terminal.terminalId];
      }
      for (const [terminalId, pending] of pendingExits) {
        if (pending.threadId === threadId) pendingExits.delete(terminalId);
      }
      const { [threadId]: _list, ...byThread } = s.byThread;
      void _list;
      const { [threadId]: _active, ...activeByThread } = s.activeByThread;
      void _active;
      return { byThread, activeByThread, backfill };
    }),
}));
