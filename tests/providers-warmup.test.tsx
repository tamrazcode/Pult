import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import type * as IpcModule from "../src/lib/ipc";
import type { InstanceInfo, Run } from "../src/lib/types";

const { providersWarmup, settingsGet, threadsList, projectsList, workspaceGlobalRoot } = vi.hoisted(
  () => ({
    providersWarmup: vi.fn(async () => undefined),
    settingsGet: vi.fn(async () => true),
    threadsList: vi.fn(async () => []),
    projectsList: vi.fn(async () => []),
    workspaceGlobalRoot: vi.fn(async () => "/workspace"),
  }),
);

vi.mock("@tanstack/react-router", () => ({
  createRootRoute: (options: unknown) => ({ options }),
  Outlet: () => <div data-testid="outlet" />,
  useRouter: () => ({
    navigate: vi.fn(async () => undefined),
    state: { location: { pathname: "/thread/t1" } },
  }),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: "/thread/t1" } }),
}));

vi.mock("../src/lib/tauri", () => ({
  isTauri: () => true,
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return {
    ...actual,
    providersWarmup,
    providersInstancesList: vi.fn(async () => []),
    settingsGet,
    threadsList,
    projectsList,
    workspaceGlobalRoot,
    runsPendingElicitations: vi.fn(async () => []),
    runsSetConfigOption: vi.fn(async () => undefined),
    onAgentProcess: vi.fn(async () => () => {}),
  };
});

vi.mock("../src/lib/providerChecks", () => ({
  preflightInstances: vi.fn(async () => undefined),
}));

vi.mock("../src/components/layout/Sidebar", () => ({ Sidebar: () => null }));
vi.mock("../src/components/layout/RightPanel", () => ({ RightPanel: () => null }));
vi.mock("../src/components/terminal/BottomTerminalDrawer", () => ({
  BottomTerminalDrawer: () => null,
}));
vi.mock("../src/components/ui/CommandPalette", () => ({
  CommandPalette: () => null,
  useGlobalHotkeys: () => undefined,
}));
vi.mock("../src/components/ui/ErrorBanner", () => ({
  ErrorBanner: () => null,
  RouteErrorCard: () => null,
}));
vi.mock("../src/components/ui/FpsOverlay", () => ({ FpsOverlay: () => null }));
vi.mock("../src/components/ui/ResizeHandle", () => ({ ResizeHandle: () => null }));
vi.mock("../src/components/chat/ElicitationModal", () => ({ ElicitationModal: () => null }));

import { Route } from "../src/routes/__root";
import { Composer } from "../src/components/chat/Composer";
import { ProviderModelPicker } from "../src/components/chat/ComposerControls";
import { useRunsStore } from "../src/stores/runs";
import { useThreadsStore } from "../src/stores/threads";
import { useUiStore } from "../src/stores/ui";

const RootLayout = Route.options.component!;

const makeInst = (id: string, displayName: string): InstanceInfo => ({
  id,
  displayName,
  enabled: true,
  driver: "acp",
  command: id,
  args: [],
  env: {},
  status: "running",
  promptImage: false,
  loadSession: false,
  modes: [],
  configOptions: [],
  authMethods: [],
  authHint: null,
});

const makeRun = (id: string, threadId: string, instanceId: string): Run => ({
  id,
  threadId,
  idx: 0,
  status: "finished",
  instanceId,
  startedAt: 100,
});

describe("providersWarmup selection vs thread restore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    providersWarmup.mockReset().mockResolvedValue(undefined);
    const claude = makeInst("claude", "Claude Code");
    const codex = makeInst("codex", "Codex");
    const gemini = makeInst("gemini", "Gemini");
    useUiStore.setState({
      instances: [claude, codex, gemini],
      selectedInstanceId: "claude",
      instanceByThread: {},
      sidebarOpen: false,
      rightPanelOpen: false,
      paletteOpen: false,
      pendingThreadId: null,
    });
    useThreadsStore.setState({
      threads: [
        {
          id: "t-codex",
          projectId: null,
          title: "Old Codex chat",
          status: "settled",
          pinned: false,
          createdAt: 10,
          updatedAt: 10,
        },
        {
          id: "t-gemini",
          projectId: null,
          title: "Old Gemini chat",
          status: "settled",
          pinned: false,
          createdAt: 20,
          updatedAt: 20,
        },
      ],
      activeThreadId: "t-codex",
      unreadIds: [],
      loaded: true,
    });
    useRunsStore.setState({
      runsByThread: {
        "t-codex": [makeRun("r-codex", "t-codex", "codex")],
        "t-gemini": [makeRun("r-gemini", "t-gemini", "gemini")],
      },
      viewsByRun: {},
      commandsByThread: {},
      queueByThread: {},
      pendingUserByThread: {},
      desiredModeByThread: {},
      desiredConfigByThread: {},
    });
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it("restoring remembered providers while browsing old chats does not trigger providersWarmup", async () => {
    const view = render(
      <>
        <RootLayout />
        <Composer threadId="t-codex" />
      </>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(useUiStore.getState().selectedInstanceId).toBe("codex");
    expect(providersWarmup).not.toHaveBeenCalledWith("codex", expect.anything());

    view.rerender(
      <>
        <RootLayout />
        <Composer threadId="t-gemini" />
      </>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(useUiStore.getState().selectedInstanceId).toBe("gemini");
    expect(providersWarmup).not.toHaveBeenCalledWith("gemini", expect.anything());
  });

  it("explicitly picking a provider in ProviderModelPicker triggers providersWarmup", async () => {
    render(
      <>
        <RootLayout />
        <ProviderModelPicker threadId="t-codex" />
      </>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    providersWarmup.mockClear();

    fireEvent.click(screen.getByRole("button", { name: /Claude Code/i }));
    fireEvent.click(screen.getByRole("button", { name: /Gemini/i }));

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1000);
    });
    expect(useUiStore.getState().selectedInstanceId).toBe("gemini");
    expect(providersWarmup).toHaveBeenCalledWith("gemini", expect.anything());
  });
});
