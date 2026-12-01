import { beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type * as IpcModule from "../src/lib/ipc";
import type { PtyInfo } from "../src/lib/types";
import type { ToolChatItem } from "../src/stores/runs";

const { terminalPtyList, terminalPtyCreate, terminalPtyKill } = vi.hoisted(() => ({
  terminalPtyList: vi.fn(async (): Promise<PtyInfo[]> => []),
  terminalPtyCreate: vi.fn(async (): Promise<PtyInfo> => ({
    terminalId: "pty-1",
    threadId: "t1",
    title: "pwsh",
    exit: null,
  })),
  terminalPtyKill: vi.fn(async (): Promise<void> => undefined),
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return {
    ...actual,
    terminalPtyList,
    terminalPtyCreate,
    terminalPtyKill,
  };
});

vi.mock("../src/components/terminal/TerminalPane", () => ({
  TerminalPane: ({ terminalId }: { terminalId: string }) => (
    <div data-testid="terminal-pane">{terminalId}</div>
  ),
}));

import { TerminalPanel } from "../src/components/terminal/TerminalPanel";
import { useRunsStore } from "../src/stores/runs";
import { useTerminalsStore } from "../src/stores/terminals";
import { useThreadsStore } from "../src/stores/threads";

describe("TerminalPanel", () => {
  beforeEach(() => {
    terminalPtyList.mockReset().mockResolvedValue([]);
    terminalPtyCreate.mockReset().mockResolvedValue({
      terminalId: "pty-1",
      threadId: "t1",
      title: "pwsh",
      exit: null,
    });
    terminalPtyKill.mockReset().mockResolvedValue(undefined);
    useTerminalsStore.setState({ byThread: {}, activeByThread: {}, backfill: {} });
    useRunsStore.setState({ runsByThread: {}, viewsByRun: {} });
    useThreadsStore.setState({
      threads: [
        {
          id: "t1",
          projectId: null,
          title: "Thread 1",
          workspace: "/repo",
          status: "draft",
          pinned: false,
          createdAt: 100,
          updatedAt: 100,
        },
      ],
      activeThreadId: "t1",
      unreadIds: [],
      loaded: true,
    });
  });

  it("shows an inline alert with the error message when terminalPtyCreate rejects", async () => {
    const user = userEvent.setup();
    terminalPtyCreate.mockRejectedValueOnce(new Error("pty spawn failed"));

    render(<TerminalPanel threadId="t1" />);

    await user.click(screen.getByRole("button", { name: /New terminal/i }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("pty spawn failed");
  });

  it("keeps an exit that arrived before the create response and a stale list", async () => {
    const user = userEvent.setup();
    let finishCreate!: (terminal: PtyInfo) => void;
    terminalPtyCreate.mockReturnValueOnce(new Promise((resolve) => (finishCreate = resolve)));
    render(<TerminalPanel threadId="t1" />);
    await user.click(screen.getByRole("button", { name: /New terminal/i }));

    const terminal: PtyInfo = {
      terminalId: "pty-fast-exit",
      threadId: "t1",
      title: "Short command",
      exit: null,
    };
    await act(async () => {
      useTerminalsStore.getState().markExit(terminal.terminalId, 9);
      finishCreate(terminal);
    });
    expect(useTerminalsStore.getState().byThread.t1[0]?.exit).toBe(9);
    act(() => useTerminalsStore.getState().setList("t1", [terminal]));
    expect(useTerminalsStore.getState().byThread.t1[0]?.exit).toBe(9);
  });

  it("keeps the tab visible and shows an alert when terminalPtyKill rejects, then removes on success", async () => {
    const user = userEvent.setup();
    terminalPtyList.mockResolvedValueOnce([
      { terminalId: "pty-1", threadId: "t1", title: "pwsh", exit: null },
    ]);
    terminalPtyKill.mockRejectedValueOnce(new Error("kill failed"));

    render(<TerminalPanel threadId="t1" />);

    const tab = await screen.findByRole("button", { name: /pwsh/i });
    expect(tab).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Kill terminal" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("kill failed");
    expect(screen.getByRole("button", { name: /pwsh/i })).toBeVisible();

    terminalPtyKill.mockResolvedValueOnce(undefined);
    await user.click(screen.getByRole("button", { name: "Kill terminal" }));

    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /pwsh/i })).toBeNull();
    });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the agent terminal row's DOM node when a running tool completes", () => {
    const tool = (status: string): ToolChatItem => ({
      type: "tool",
      toolCallId: "exec-1",
      title: "npm test",
      kind: "execute",
      status,
      locations: [],
      rawOutput: { text: "ok" },
    });
    useRunsStore.setState({
      runsByThread: {
        t1: [
          { id: "r1", threadId: "t1", idx: 0, status: "running", instanceId: "mock", startedAt: 0 },
        ],
      },
      viewsByRun: { r1: { items: [tool("running")], streaming: true } },
    });

    const { container } = render(<TerminalPanel threadId="t1" />);
    const row = container.querySelector('[data-agent-terminal="exec-1"]');
    expect(row).not.toBeNull();
    expect(screen.getByText("running")).toBeInTheDocument();

    act(() => {
      useRunsStore.setState({
        viewsByRun: { r1: { items: [tool("completed")], streaming: false } },
      });
    });

    // Same node: a key that includes the status would remount (and flash) it.
    expect(container.querySelector('[data-agent-terminal="exec-1"]')).toBe(row);
    expect(screen.getByText("completed")).toBeInTheDocument();
  });
});
