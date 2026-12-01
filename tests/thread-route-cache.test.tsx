import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, render, screen, waitFor } from "@testing-library/react";
import type * as IpcModule from "../src/lib/ipc";
import type {
  GitDiffSummary,
  GitStatus,
  InstanceInfo,
  Run,
  Thread,
  ThreadDetail,
} from "../src/lib/types";

const ipcMocks = vi.hoisted(() => {
  let currentThreadId = "t1";
  return {
    getCurrentThreadId: () => currentThreadId,
    setCurrentThreadId: (id: string) => {
      currentThreadId = id;
    },
    threadsGet: vi.fn<(id: string) => Promise<ThreadDetail>>(),
    gitStatus: vi.fn<(id: string) => Promise<GitStatus>>(),
    gitDiffSummary: vi.fn<(id: string) => Promise<GitDiffSummary>>(),
    gitGhAvailable: vi.fn(async () => false),
    gitCheckpointsList: vi.fn(async () => [] as string[]),
    orchestratorTasksList: vi.fn(async () => []),
    providersInstancesList: vi.fn(async () => [] as InstanceInfo[]),
    mcpActiveForThread: vi.fn(async () => []),
    workspaceTree: vi.fn(async () => ({ entries: [], truncated: false })),
    terminalPtyList: vi.fn(async () => []),
    browserState: vi.fn(async () => null),
    browserSetBounds: vi.fn(async () => undefined),
    onBrowserNavigated: vi.fn(async () => () => {}),
    onAgentProcess: vi.fn(async () => () => {}),
  };
});

const mountCounts = vi.hoisted(() => ({
  diffMount: vi.fn(),
  diffUnmount: vi.fn(),
}));

vi.mock("@tanstack/react-router", () => ({
  createFileRoute: () => (options: unknown) => ({
    options,
    useParams: () => ({ threadId: ipcMocks.getCurrentThreadId() }),
  }),
  useRouter: () => ({ navigate: vi.fn(async () => undefined) }),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: `/thread/${ipcMocks.getCurrentThreadId()}` } }),
}));

vi.mock("../src/lib/tauri", () => ({
  isTauri: () => true,
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return {
    ...actual,
    threadsGet: ipcMocks.threadsGet,
    gitStatus: ipcMocks.gitStatus,
    gitDiffSummary: ipcMocks.gitDiffSummary,
    gitGhAvailable: ipcMocks.gitGhAvailable,
    gitCheckpointsList: ipcMocks.gitCheckpointsList,
    orchestratorTasksList: ipcMocks.orchestratorTasksList,
    providersInstancesList: ipcMocks.providersInstancesList,
    mcpActiveForThread: ipcMocks.mcpActiveForThread,
    workspaceTree: ipcMocks.workspaceTree,
    terminalPtyList: ipcMocks.terminalPtyList,
    browserState: ipcMocks.browserState,
    browserSetBounds: ipcMocks.browserSetBounds,
    onBrowserNavigated: ipcMocks.onBrowserNavigated,
    onAgentProcess: ipcMocks.onAgentProcess,
  };
});

vi.mock("../src/components/chat/Markdown", () => ({
  default: ({ text }: { text: string }) => <div>{text}</div>,
}));

vi.mock("../src/components/diff/DiffPanel", async () => {
  const React = await import("react");
  const { useGitStore } = await import("../src/stores/git");
  return {
    DiffPanel: ({ threadId }: { threadId: string | null }) => {
      const refresh = useGitStore((s) => s.refresh);
      React.useEffect(() => {
        mountCounts.diffMount(threadId);
        const cur = threadId ? useGitStore.getState().byThread[threadId] : undefined;
        if (threadId && (!cur || (!cur.diff && !cur.notRepo && !cur.loading))) {
          void refresh(threadId);
        }
        return () => {
          mountCounts.diffUnmount(threadId);
        };
      }, [threadId, refresh]);
      return <div data-testid="diff-panel-mock">{threadId}</div>;
    },
  };
});

import { Route } from "../src/routes/thread.$threadId";
import { RightPanel } from "../src/components/layout/RightPanel";
import { useGitStore } from "../src/stores/git";
import { useRunsStore } from "../src/stores/runs";
import { useSubagentsStore } from "../src/stores/subagents";
import { useThreadsStore } from "../src/stores/threads";
import { useUiStore } from "../src/stores/ui";

const ThreadRoute = Route.options.component!;

const makeThread = (id: string): Thread => ({
  id,
  projectId: null,
  title: `Thread ${id}`,
  workspace: "/repo",
  status: "settled",
  pinned: false,
  createdAt: 100,
  updatedAt: 200,
});

const makeRun = (id: string, threadId: string): Run => ({
  id,
  threadId,
  idx: 0,
  status: "finished",
  instanceId: "claude",
  startedAt: 100,
});

const makeDetail = (id: string): ThreadDetail => ({
  thread: makeThread(id),
  runs: [makeRun(`run-${id}`, id)],
  events: [
    {
      id: `evt-${id}`,
      runId: `run-${id}`,
      seq: 1,
      ts: 101,
      kind: "user_message",
      payload: { text: `Message in ${id}`, images: [] },
    },
  ],
  queue: [],
  activeRunId: null,
});

const makeStatus = (): GitStatus => ({
  repoRoot: "/repo",
  branch: "main",
  upstream: null,
  ahead: 0,
  behind: 0,
  entries: [],
});

const makeDiff = (): GitDiffSummary => ({
  repoRoot: "/repo",
  base: "HEAD",
  totalAdded: 0,
  totalRemoved: 0,
  files: [],
});

describe("ThreadRoute cached navigation and RightPanel stability", () => {
  beforeEach(() => {
    mountCounts.diffMount.mockReset();
    mountCounts.diffUnmount.mockReset();
    ipcMocks.threadsGet.mockReset().mockImplementation(async (id) => makeDetail(id));
    ipcMocks.gitStatus.mockReset().mockImplementation(async () => makeStatus());
    ipcMocks.gitDiffSummary.mockReset().mockImplementation(async () => makeDiff());
    ipcMocks.gitGhAvailable.mockReset().mockResolvedValue(false);
    ipcMocks.gitCheckpointsList.mockReset().mockResolvedValue([]);
    ipcMocks.orchestratorTasksList.mockReset().mockResolvedValue([]);
    ipcMocks.providersInstancesList.mockReset().mockResolvedValue([
      {
        id: "claude",
        displayName: "Claude",
        enabled: true,
        driver: "acp",
        command: "claude",
        args: [],
        env: {},
        status: "running",
        promptImage: false,
        loadSession: false,
        modes: [],
        configOptions: [],
        authMethods: [],
        authHint: null,
      },
    ]);
    ipcMocks.mcpActiveForThread.mockReset().mockResolvedValue([]);

    useThreadsStore.setState({
      threads: [makeThread("t1"), makeThread("t2"), makeThread("t3")],
      activeThreadId: "t1",
      unreadIds: [],
      loaded: true,
    });
    useRunsStore.setState({
      runsByThread: {},
      viewsByRun: {},
      commandsByThread: {},
      queueByThread: {},
      pendingUserByThread: {},
    });
    useGitStore.setState({ byThread: {}, ghAvailable: false, ghLoaded: true });
    useSubagentsStore.setState({ tasks: {}, order: [], finished: {} });
    useUiStore.setState({
      rightPanelOpen: true,
      rightPanelTab: "diff",
      selectedInstanceId: "claude",
      instances: [
        {
          id: "claude",
          displayName: "Claude",
          enabled: true,
          driver: "acp",
          command: "claude",
          args: [],
          env: {},
          status: "running",
          promptImage: false,
          loadSession: false,
          modes: [],
          configOptions: [],
          authMethods: [],
          authHint: null,
        },
      ],
      instanceByThread: {},
    });
  });

  afterEach(() => {
    vi.clearAllMocks();
  });

  it("does not flash Loading..., double-remount RightPanel, or re-fetch IPCs when returning to a cached thread", async () => {
    ipcMocks.setCurrentThreadId("t1");
    const view = render(
      <>
        <ThreadRoute />
        <RightPanel width={420} />
      </>,
    );

    await waitFor(() => expect(screen.getByText("Message in t1")).toBeInTheDocument());

    ipcMocks.setCurrentThreadId("t2");
    act(() => {
      useThreadsStore.getState().setActiveThread("t2");
    });
    view.rerender(
      <>
        <ThreadRoute />
        <RightPanel width={420} />
      </>,
    );
    await waitFor(() => expect(screen.getByText("Message in t2")).toBeInTheDocument());

    // Both t1 and t2 are now warm in the P1-6 cache. Reset counters and switch back to t1.
    mountCounts.diffMount.mockClear();
    mountCounts.diffUnmount.mockClear();
    ipcMocks.threadsGet.mockClear();
    ipcMocks.gitStatus.mockClear();
    ipcMocks.gitDiffSummary.mockClear();
    ipcMocks.gitCheckpointsList.mockClear();
    ipcMocks.orchestratorTasksList.mockClear();
    ipcMocks.providersInstancesList.mockClear();

    ipcMocks.setCurrentThreadId("t1");
    act(() => {
      useThreadsStore.getState().setActiveThread("t1");
    });
    view.rerender(
      <>
        <ThreadRoute />
        <RightPanel width={420} />
      </>,
    );

    // Must render cached transcript immediately on the very first frame (never "Loading...").
    expect(screen.queryByText("LoadingвЂ¦")).toBeNull();
    expect(screen.getByText("Message in t1")).toBeInTheDocument();

    // RightPanel DiffPanel must mount once for t1 (no null bounce / double remount).
    expect(mountCounts.diffMount).toHaveBeenCalledTimes(1);
    expect(mountCounts.diffMount).toHaveBeenCalledWith("t1");

    // Returning to a cached thread must not re-fire the IPC storm.
    expect(ipcMocks.threadsGet).not.toHaveBeenCalled();
    expect(ipcMocks.gitStatus).not.toHaveBeenCalled();
    expect(ipcMocks.gitDiffSummary).not.toHaveBeenCalled();
    expect(ipcMocks.gitCheckpointsList).not.toHaveBeenCalled();
    expect(ipcMocks.orchestratorTasksList).not.toHaveBeenCalled();
    expect(ipcMocks.providersInstancesList).not.toHaveBeenCalled();
  });

  it("reloads an evicted or uncached thread via loadThread", async () => {
    ipcMocks.setCurrentThreadId("t3");
    act(() => {
      useThreadsStore.getState().setActiveThread("t3");
    });
    render(<ThreadRoute />);

    await waitFor(() => expect(screen.getByText("Message in t3")).toBeInTheDocument());
    expect(ipcMocks.threadsGet).toHaveBeenCalledWith("t3");
  });
});
