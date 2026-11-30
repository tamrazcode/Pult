import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type * as IpcModule from "../src/lib/ipc";
import type { Project, Run, Thread } from "../src/lib/types";

const {
  navigate,
  historyBack,
  historyForward,
  threadsList,
  threadsRename,
  threadsSetPinned,
  threadsSetStatus,
  threadsDelete,
  projectsList,
  projectsUpdate,
  projectsDelete,
  providersInstancesList,
  settingsGet,
  settingsSet,
  runsCancel,
  workspaceFiles,
} = vi.hoisted(() => ({
  navigate: vi.fn(),
  historyBack: vi.fn(),
  historyForward: vi.fn(),
  threadsList: vi.fn(async (): Promise<Thread[]> => []),
  threadsRename: vi.fn(async () => undefined),
  threadsSetPinned: vi.fn(async () => undefined),
  threadsSetStatus: vi.fn(async () => undefined),
  threadsDelete: vi.fn(async () => undefined),
  projectsList: vi.fn(async (): Promise<Project[]> => []),
  projectsUpdate: vi.fn(async (id: string, patch: Partial<Project>): Promise<Project> => ({
    id,
    name: patch.name ?? "Project",
    rootPath: `C:\\work\\${id}`,
    color: patch.color ?? "#346bf1",
    worktreeStrategy: patch.worktreeStrategy ?? "root",
    pinned: patch.pinned ?? false,
    createdAt: 100,
  })),
  projectsDelete: vi.fn(async () => undefined),
  providersInstancesList: vi.fn(async () => []),
  settingsGet: vi.fn(async (): Promise<unknown> => null),
  settingsSet: vi.fn(async () => undefined),
  runsCancel: vi.fn(async () => undefined),
  workspaceFiles: vi.fn(async () => []),
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return {
    ...actual,
    threadsList,
    threadsRename,
    threadsSetPinned,
    threadsSetStatus,
    threadsDelete,
    projectsList,
    projectsUpdate,
    projectsDelete,
    providersInstancesList,
    settingsGet,
    settingsSet,
    runsCancel,
    workspaceFiles,
    onThreadUpdate: vi.fn(async () => () => {}),
    onAgentProcess: vi.fn(async () => () => {}),
  };
});

vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({
    navigate,
    history: {
      back: historyBack,
      forward: historyForward,
      canGoBack: () => false,
    },
  }),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: "/chat" } }),
}));

import { Composer } from "../src/components/chat/Composer";
import { Sidebar } from "../src/components/layout/Sidebar";
import { FadeText } from "../src/components/ui/FadeText";
import { useProjectsStore } from "../src/stores/projects";
import { useRunsStore } from "../src/stores/runs";
import { buildSidebarGroups, useThreadsStore } from "../src/stores/threads";
import { useUiStore } from "../src/stores/ui";
import { useDraftsStore } from "../src/stores/drafts";
import { useSubagentsStore } from "../src/stores/subagents";

const makeProject = (
  id: string,
  name: string,
  opts: Partial<Omit<Project, "id" | "name">> = {},
): Project => ({
  id,
  name,
  rootPath: `C:\\work\\${id}`,
  color: "#346bf1",
  worktreeStrategy: "root",
  pinned: false,
  createdAt: 100,
  ...opts,
});

const makeThread = (
  id: string,
  title: string,
  opts: Partial<Omit<Thread, "id" | "title">> = {},
): Thread => ({
  id,
  projectId: null,
  title,
  status: "draft",
  pinned: false,
  createdAt: 100,
  updatedAt: 100,
  ...opts,
});

describe("buildSidebarGroups", () => {
  it("reads each thread's project id a bounded number of times across 100 projects", () => {
    const projects = Array.from({ length: 100 }, (_, index) =>
      makeProject(`p-${index}`, `Project ${index}`),
    );
    let reads = 0;
    const threads = Array.from({ length: 3_000 }, (_, index) => {
      const thread = makeThread(`t-${index}`, `Topic ${index}`, { updatedAt: index });
      const projectId = projects[index % projects.length].id;
      return Object.defineProperty(thread, "projectId", {
        get: () => {
          reads += 1;
          return projectId;
        },
      });
    });

    const groups = buildSidebarGroups(projects, threads, {
      query: "Topic",
      filter: "all",
      unreadIds: new Set(),
    });

    expect(groups).toHaveLength(100);
    expect(groups.every((group) => group.threads.length === 30)).toBe(true);
    expect(reads).toBeLessThanOrEqual(threads.length * 2);
  });

  it("sorts pinned projects above unpinned and alphabetically within each tier", () => {
    const projects = [
      makeProject("p-z", "Zeta", { pinned: false }),
      makeProject("p-b", "Beta", { pinned: true }),
      makeProject("p-a", "Alpha", { pinned: false }),
      makeProject("p-g", "Gamma", { pinned: true }),
    ];

    const groups = buildSidebarGroups(projects, [], {
      query: "",
      filter: "all",
      unreadIds: new Set(),
    });

    expect(groups.map((g) => g.project?.name)).toEqual(["Beta", "Gamma", "Alpha", "Zeta"]);
  });

  it("sorts pinned threads above unpinned inside a project, then by updatedAt descending", () => {
    const projects = [makeProject("p1", "Alpha")];
    const threads = [
      makeThread("u-old", "Unpinned Old", { projectId: "p1", pinned: false, updatedAt: 100 }),
      makeThread("u-new", "Unpinned New", { projectId: "p1", pinned: false, updatedAt: 300 }),
      makeThread("p-old", "Pinned Old", { projectId: "p1", pinned: true, updatedAt: 50 }),
      makeThread("p-new", "Pinned New", { projectId: "p1", pinned: true, updatedAt: 200 }),
    ];

    const groups = buildSidebarGroups(projects, threads, {
      query: "",
      filter: "all",
      unreadIds: new Set(),
    });

    expect(groups[0].threads.map((t) => t.id)).toEqual(["p-new", "p-old", "u-new", "u-old"]);
  });

  it("excludes archived threads by default and shows only archived threads for filter 'archived'", () => {
    const projects = [makeProject("p1", "Alpha")];
    const threads = [
      makeThread("active", "Active thread", { projectId: "p1", status: "draft" }),
      makeThread("arch", "Archived thread", { projectId: "p1", status: "archived" }),
    ];

    const defaultGroups = buildSidebarGroups(projects, threads, {
      query: "",
      filter: "all",
      unreadIds: new Set(),
    });
    expect(defaultGroups.flatMap((g) => g.threads.map((t) => t.id))).toEqual(["active"]);

    const archivedGroups = buildSidebarGroups(projects, threads, {
      query: "",
      filter: "archived",
      unreadIds: new Set(),
    });
    expect(archivedGroups.flatMap((g) => g.threads.map((t) => t.id))).toEqual(["arch"]);
  });

  it("filters by unreadIds when filter is 'unread'", () => {
    const projects = [makeProject("p1", "Alpha")];
    const threads = [
      makeThread("t1", "Unread one", { projectId: "p1", status: "draft" }),
      makeThread("t2", "Read one", { projectId: "p1", status: "draft" }),
      makeThread("t3", "Archived unread", { projectId: "p1", status: "archived" }),
    ];

    const groups = buildSidebarGroups(projects, threads, {
      query: "",
      filter: "unread",
      unreadIds: new Set(["t1", "t3"]),
    });

    expect(groups.flatMap((g) => g.threads.map((t) => t.id))).toEqual(["t1"]);
  });

  it("filters thread titles by query across groups", () => {
    const projects = [makeProject("p1", "Alpha"), makeProject("p2", "Beta")];
    const threads = [
      makeThread("t1", "Fix auth bug", { projectId: "p1", updatedAt: 300 }),
      makeThread("t2", "Update readme", { projectId: "p1", updatedAt: 200 }),
      makeThread("t3", "Auth token refresh", { projectId: "p2", updatedAt: 100 }),
      makeThread("t4", "Auth modal", { projectId: null, updatedAt: 50 }),
    ];

    const groups = buildSidebarGroups(projects, threads, {
      query: "auth",
      filter: "all",
      unreadIds: new Set(),
    });

    expect(groups.flatMap((g) => g.threads.map((t) => t.id))).toEqual(["t1", "t3", "t4"]);
  });

  it("returns a matching project and every thread in that project", () => {
    const alpha = makeProject("p1", "Alpha");
    const threads = [
      makeThread("t1", "Fix login", { projectId: "p1", updatedAt: 200 }),
      makeThread("t2", "Update docs", { projectId: "p1", updatedAt: 100 }),
      makeThread("t3", "Elsewhere", { projectId: "p2" }),
    ];
    const groups = buildSidebarGroups([alpha, makeProject("p2", "Beta")], threads, {
      query: "aLpHa",
      filter: "all",
      unreadIds: new Set(),
    });
    expect(groups).toHaveLength(1);
    expect(groups[0].project).toEqual(alpha);
    expect(groups[0].threads.map((thread) => thread.id)).toEqual(["t1", "t2"]);
  });

  it("hides a query-matched project when filter is 'unread' and it has no unread threads, but shows it with filter 'all'", () => {
    const alpha = makeProject("p1", "Alpha");
    const beta = makeProject("p2", "Beta");
    const threads = [
      makeThread("t1", "Fix login", { projectId: "p1", updatedAt: 200 }),
      makeThread("t2", "Update docs", { projectId: "p1", updatedAt: 100 }),
      makeThread("t3", "Unread elsewhere", { projectId: "p2", updatedAt: 300 }),
    ];

    const unreadGroups = buildSidebarGroups([alpha, beta], threads, {
      query: "alpha",
      filter: "unread",
      unreadIds: new Set(["t3"]),
    });
    expect(unreadGroups).toEqual([]);

    const allGroups = buildSidebarGroups([alpha, beta], threads, {
      query: "alpha",
      filter: "all",
      unreadIds: new Set(["t3"]),
    });
    expect(allGroups).toHaveLength(1);
    expect(allGroups[0].project).toEqual(alpha);
    expect(allGroups[0].threads.map((thread) => thread.id)).toEqual(["t1", "t2"]);
  });

  it("places 'No project' group last only when non-empty", () => {
    const projects = [makeProject("p1", "Alpha")];
    const withOrphan = [
      makeThread("t1", "In Alpha", { projectId: "p1" }),
      makeThread("t2", "Loose thread", { projectId: null }),
    ];

    const groupsWithOrphan = buildSidebarGroups(projects, withOrphan, {
      query: "",
      filter: "all",
      unreadIds: new Set(),
    });
    expect(groupsWithOrphan.map((g) => g.project?.id ?? null)).toEqual(["p1", null]);
    expect(groupsWithOrphan.at(-1)?.threads.map((t) => t.id)).toEqual(["t2"]);

    const withoutOrphan = [makeThread("t1", "In Alpha", { projectId: "p1" })];
    const groupsWithoutOrphan = buildSidebarGroups(projects, withoutOrphan, {
      query: "",
      filter: "all",
      unreadIds: new Set(),
    });
    expect(groupsWithoutOrphan.some((g) => g.project === null)).toBe(false);
  });
});

it("truncates sidebar labels without a ResizeObserver for each label", () => {
  let observed = 0;
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {
        observed += 1;
      }
      disconnect() {}
    },
  );
  try {
    render(<FadeText text="A complete accessible title" />);
    expect(screen.getByText("A complete accessible title")).toBeInTheDocument();
    expect(observed).toBe(0);
  } finally {
    vi.unstubAllGlobals();
  }
});

describe("Sidebar", () => {
  const alpha = makeProject("p1", "Alpha", { color: "#346bf1" });
  const beta = makeProject("p2", "Beta", { color: "#10b981", pinned: true });
  const seededThreads: Thread[] = [
    makeThread("t1", "Fix login bug", { projectId: "p1", status: "draft", updatedAt: 400 }),
    makeThread("t2", "Refactor sidebar", { projectId: "p2", status: "draft", updatedAt: 300 }),
    makeThread("t3", "Standalone note", { projectId: null, status: "draft", updatedAt: 200 }),
  ];

  let writeText: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    navigate.mockReset().mockResolvedValue(undefined);
    historyBack.mockReset();
    historyForward.mockReset();
    projectsList.mockReset().mockResolvedValue([alpha, beta]);
    projectsUpdate.mockReset().mockImplementation(async (id: string, patch: Partial<Project>) => ({
      ...(id === alpha.id ? alpha : beta),
      ...patch,
    }));
    projectsDelete.mockReset().mockResolvedValue(undefined);
    threadsList.mockReset().mockResolvedValue(seededThreads);
    threadsRename.mockReset().mockResolvedValue(undefined);
    threadsSetPinned.mockReset().mockResolvedValue(undefined);
    threadsSetStatus.mockReset().mockResolvedValue(undefined);
    threadsDelete.mockReset().mockResolvedValue(undefined);
    providersInstancesList.mockReset().mockResolvedValue([]);
    settingsGet.mockReset().mockResolvedValue(null);
    settingsSet.mockReset().mockResolvedValue(undefined);
    runsCancel.mockReset().mockResolvedValue(undefined);
    workspaceFiles.mockReset().mockResolvedValue([]);

    useProjectsStore.setState({
      projects: [alpha, beta],
      selectedProjectId: null,
      loaded: true,
    });
    useThreadsStore.setState({
      threads: seededThreads,
      activeThreadId: null,
      loaded: true,
      unreadIds: ["t1"],
    } as never);
    useUiStore.setState({
      instances: [],
      selectedInstanceId: null,
      collapsedProjects: [],
      paletteOpen: false,
    });
    useDraftsStore.setState({ byThread: {} });
    useSubagentsStore.setState({ tasks: {}, order: [], finished: {} });
    useRunsStore.setState({
      runsByThread: {},
      viewsByRun: {},
      appliedEvents: {},
      commandsByThread: {},
      queueByThread: {},
      activeElicitation: null,
      waitingThreadIds: new Set(),
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("mounts only a viewport of 3000 threads and shows later rows when scrolled", async () => {
    const threads = Array.from({ length: 3_000 }, (_, index) =>
      makeThread(`large-${index}`, `Topic ${index}`, {
        projectId: alpha.id,
        updatedAt: 3_000 - index,
      }),
    );
    threadsList.mockResolvedValue(threads);
    useThreadsStore.setState({ threads });

    render(<Sidebar width={288} />);
    const list = screen.getByRole("navigation");
    const mountedThreads = () => [
      ...list.querySelectorAll<HTMLAnchorElement>('a[href^="/thread/"]'),
    ];
    expect(mountedThreads().some((link) => link.textContent?.includes("Topic 0"))).toBe(true);
    expect(mountedThreads().length).toBeLessThan(100);

    Object.defineProperty(list, "clientHeight", { configurable: true, value: 360 });
    list.scrollTop = 36_000;
    fireEvent.scroll(list);
    const visible = mountedThreads();
    expect(visible.length).toBeGreaterThan(0);
    expect(visible.length).toBeLessThan(100);
    expect(visible.some((link) => link.getAttribute("href") === "/thread/large-0")).toBe(false);
    expect(visible.some((link) => Number(link.getAttribute("href")?.split("-").at(-1)) > 300)).toBe(
      true,
    );

    list.scrollTop = 0;
    fireEvent.scroll(list);
    fireEvent.contextMenu(screen.getByText("Topic 0"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Rename" }));
    const title = screen.getByRole("textbox", { name: "Thread title" });
    expect(title).toHaveFocus();
    fireEvent.change(title, { target: { value: "Edited while scrolling" } });

    list.scrollTop = 36_000;
    fireEvent.scroll(list);
    expect(title).toHaveFocus();
    expect(title).toHaveValue("Edited while scrolling");
    fireEvent.keyDown(title, { key: "Enter" });
    await waitFor(() =>
      expect(threadsRename).toHaveBeenCalledWith("large-0", "Edited while scrolling"),
    );
  });

  it("marks a thread whose run waits for a decision instead of a spinner", () => {
    useThreadsStore.setState({
      threads: [makeThread("t1", "Needs answer", { status: "working", updatedAt: 400 })],
      activeThreadId: null,
      loaded: true,
      unreadIds: [],
    } as never);
    const runs = useRunsStore.getState();
    runs.registerRun({
      id: "r1",
      threadId: "t1",
      idx: 0,
      status: "running",
      instanceId: "mock",
      startedAt: 0,
    });
    runs.receiveRunEvent("r1", {
      id: "decision",
      runId: "r1",
      seq: 0,
      ts: 0,
      kind: "approval_request",
      payload: { requestId: "p1", title: "Write file", options: [] },
    });

    render(<Sidebar width={288} />);

    expect(screen.getByLabelText("Waiting for your decision")).toBeInTheDocument();
  });

  it("omits legacy shelf headings and 'New thread with workspace' button", () => {
    render(<Sidebar width={288} />);

    expect(screen.queryByText(/^drafts$/i)).toBeNull();
    expect(screen.queryByText(/^snoozed$/i)).toBeNull();
    expect(screen.queryByText(/^settled$/i)).toBeNull();
    expect(screen.queryByText(/^pinned$/i)).toBeNull();
    expect(screen.queryByRole("button", { name: /new thread with workspace/i })).toBeNull();
  });

  it("renders project rows with hover surface, colored initials badge, star, '+' new thread button, and right-aligned chevron without a thread count", () => {
    render(<Sidebar width={288} />);

    const alphaName = screen.getByText("Alpha");
    expect(alphaName).toBeVisible();
    const row = alphaName.closest<HTMLElement>("[data-project-row]");
    expect(row).not.toBeNull();
    expect(row).toHaveClass("hover:bg-hover");
    expect(within(row!).queryByText(/^\d+$/)).toBeNull();

    const badge = row!.querySelector<HTMLElement>("[data-project-badge]");
    expect(badge).not.toBeNull();
    expect(badge!.textContent?.trim()).toBe("AL");
    expect(badge!.style.color).toBe("rgb(52, 107, 241)");
    expect(badge).toHaveClass("h-4", "w-4");
    expect(badge).not.toHaveClass("h-5", "w-5", "h-6", "w-6");

    const nameToggle = alphaName.closest("button");
    expect(nameToggle).not.toBeNull();
    expect(nameToggle).toHaveAttribute("aria-expanded", "true");
    expect(nameToggle).not.toHaveAttribute("data-project-chevron");
    expect(
      nameToggle!.querySelector("svg.lucide-chevron-down, svg.lucide-chevron-right"),
    ).toBeNull();

    const starButtons = within(row!).getAllByRole("button", { name: /^(?:un)?star project$/i });
    expect(starButtons).toHaveLength(1);

    const newThreadBtn = within(row!).getByRole("button", { name: "New thread in project" });
    expect(newThreadBtn).toBeInTheDocument();
    expect(
      nameToggle!.compareDocumentPosition(starButtons[0]!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(
      starButtons[0]!.compareDocumentPosition(newThreadBtn) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    const chevronBtn = row!.querySelector<HTMLButtonElement>(
      'button[data-project-chevron="right"]',
    );
    expect(chevronBtn).not.toBeNull();
    expect(chevronBtn).toHaveAttribute("aria-expanded", "true");
    expect(
      chevronBtn!.querySelector("svg.lucide-chevron-down, svg.lucide-chevron-right"),
    ).not.toBeNull();
    expect(row!.lastElementChild).toBe(chevronBtn);
    expect(
      newThreadBtn.compareDocumentPosition(chevronBtn!) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    fireEvent.click(newThreadBtn);
    expect(useProjectsStore.getState().selectedProjectId).toBe(alpha.id);
    expect(navigate).toHaveBeenCalledWith({ to: "/chat" });
  });

  it("renders 'No project' row in project shape, without a count, with a collapse chevron and pl-9 thread links", () => {
    useThreadsStore.setState({ activeThreadId: "t1" });
    render(<Sidebar width={288} />);

    const noProjectLabel = screen.getByText("No project");
    expect(noProjectLabel).toHaveClass("font-medium");
    const noProjectRow = noProjectLabel.closest("button")!.parentElement as HTMLElement;
    expect(noProjectRow).toHaveClass("flex", "items-center", "pl-3", "pr-2", "py-1.5");
    expect(noProjectRow.querySelector("svg.lucide-square-dashed")).not.toBeNull();
    expect(within(noProjectRow).queryByText(/^\d+$/)).toBeNull();

    const chevron = noProjectRow.querySelector<HTMLButtonElement>(
      'button[data-project-chevron="right"]',
    )!;
    expect(chevron).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByText("Standalone note")).toBeVisible();
    fireEvent.click(chevron);
    expect(screen.queryByText("Standalone note")).toBeNull();
    expect(chevron).toHaveAttribute("aria-expanded", "false");

    const activeLink = screen.getByText("Fix login bug").closest("a") as HTMLElement;
    expect(activeLink).toHaveClass("pl-9");
    const activeThreadRow = activeLink.parentElement as HTMLElement;
    expect(activeThreadRow).toHaveClass("bg-active");
    expect(activeThreadRow).not.toHaveClass("pl-9");
    const threadList = activeThreadRow.parentElement as HTMLElement;
    expect(threadList).not.toHaveClass("pl-9");

    const inactiveLink = screen.getByText("Refactor sidebar").closest("a") as HTMLElement;
    expect(inactiveLink).toHaveClass("pl-9");
    expect(inactiveLink.parentElement).toHaveClass("hover:bg-hover");
    expect(inactiveLink.parentElement).not.toHaveClass("pl-9");
  });

  it("shows a draft pencil only on inactive threads with a non-empty draft", () => {
    useThreadsStore.setState({ activeThreadId: "t1" });
    useDraftsStore.setState({
      byThread: { t1: "active draft", t2: "inactive draft", t3: "   " },
    });
    const { container } = render(<Sidebar width={288} />);

    const draftIcons = container.querySelectorAll('[data-draft="true"]');
    expect(draftIcons).toHaveLength(1);
    expect(draftIcons[0]!.closest("a")).toHaveAttribute("href", "/thread/t2");
    expect(screen.getByLabelText("Draft")).toBeInTheDocument();
  });

  it("does not render a left running status dot for a working thread", () => {
    useThreadsStore.setState({
      threads: [makeThread("t1", "Working thread", { projectId: "p1", status: "working" })],
      activeThreadId: null,
      unreadIds: new Set(),
      loaded: true,
    } as never);
    const { container } = render(<Sidebar width={288} />);

    const link = container.querySelector('a[href="/thread/t1"]') as HTMLElement;
    expect(link).not.toBeNull();
    expect(link.querySelector('[aria-label="Working"]')).toBeNull();
  });

  it("collapsing a project hides its nested threads", async () => {
    render(<Sidebar width={288} />);

    expect(screen.getByText("Fix login bug")).toBeVisible();

    const alphaText = screen.getByText("Alpha");
    const toggle =
      alphaText.closest("button") ??
      alphaText.parentElement?.querySelector("button") ??
      alphaText.closest("[data-project-row]")?.querySelector("button");
    expect(toggle).not.toBeNull();

    await userEvent.click(toggle!);

    expect(screen.queryByText("Fix login bug")).toBeNull();
  });

  it("search input filters threads across groups", async () => {
    render(<Sidebar width={288} />);

    const searchInput =
      screen.queryByRole("searchbox") ??
      screen.queryByPlaceholderText(/search/i) ??
      screen.getByLabelText(/search/i);

    await userEvent.type(searchInput, "login");

    expect(screen.getByText("Fix login bug")).toBeVisible();
    expect(screen.queryByText("Refactor sidebar")).toBeNull();
    expect(screen.queryByText("Standalone note")).toBeNull();
  });

  it("searching a project name shows all its threads and excludes other projects", async () => {
    useThreadsStore.setState({
      threads: [...seededThreads, makeThread("t4", "Update docs", { projectId: "p1" })],
    });
    render(<Sidebar width={288} />);
    await userEvent.type(screen.getByLabelText("Search projects and threads"), "alpha");
    expect(screen.getByText("Alpha")).toBeVisible();
    expect(screen.getByText("Fix login bug")).toBeVisible();
    expect(screen.getByText("Update docs")).toBeVisible();
    expect(screen.queryByText("Beta")).toBeNull();
    expect(screen.queryByText("Refactor sidebar")).toBeNull();
    expect(screen.queryByText("Standalone note")).toBeNull();
  });

  it("hides a query-matched project with no unread threads when filter is 'unread' and renders it with filter 'all'", async () => {
    useThreadsStore.setState({
      threads: [...seededThreads, makeThread("t4", "Beta follow-up", { projectId: "p2" })],
    });
    render(<Sidebar width={288} />);

    await userEvent.type(screen.getByLabelText("Search projects and threads"), "beta");
    expect(screen.getByText("Beta")).toBeVisible();
    expect(screen.getByText("Refactor sidebar")).toBeVisible();
    expect(screen.getByText("Beta follow-up")).toBeVisible();

    await userEvent.click(screen.getByRole("button", { name: "Filter threads" }));
    await userEvent.click(screen.getByRole("menuitemradio", { name: "Unread" }));
    expect(screen.queryByText("Beta")).toBeNull();
    expect(screen.queryByText("Refactor sidebar")).toBeNull();
    expect(screen.queryByText("Beta follow-up")).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Filter threads" }));
    await userEvent.click(screen.getByRole("menuitemradio", { name: "All threads" }));
    expect(screen.getByText("Beta")).toBeVisible();
    expect(screen.getByText("Refactor sidebar")).toBeVisible();
    expect(screen.getByText("Beta follow-up")).toBeVisible();
  });

  it("renders only the right unread dot and keeps the left draft icon", () => {
    useDraftsStore.setState({ byThread: { t2: "unsent draft" } });
    render(<Sidebar width={288} />);

    const unreadLink = screen.getByText("Fix login bug").closest("a") as HTMLElement;
    const unreadDots = unreadLink.querySelectorAll('[data-unread="true"]');
    expect(unreadDots).toHaveLength(1);
    expect(unreadDots[0]).toHaveClass("ml-auto", "bg-accent", "rounded-full");
    expect(unreadLink.querySelector('[data-draft="true"]')).toBeNull();

    const draftLink = screen.getByText("Refactor sidebar").closest("a") as HTMLElement;
    expect(draftLink.querySelector('[data-draft="true"]')).not.toBeNull();
    expect(draftLink.querySelectorAll('[data-unread="true"]')).toHaveLength(0);
  });

  it("renders an unread dot for threads in unreadIds", () => {
    render(<Sidebar width={288} />);

    const unreadRow = screen.getByText("Fix login bug").closest("a, button");
    const readRow = screen.getByText("Refactor sidebar").closest("a, button");
    expect(unreadRow).not.toBeNull();
    expect(readRow).not.toBeNull();

    const unreadDotSelector =
      '[data-unread="true"], [aria-label*="unread" i], [title*="unread" i], span.rounded-full';
    expect(unreadRow!.querySelector(unreadDotSelector)).not.toBeNull();
    expect(readRow!.querySelector(unreadDotSelector)).toBeNull();
    expect(unreadRow!.querySelectorAll("span.rounded-full")).toHaveLength(1);
    expect(unreadRow!.querySelector("span.ml-auto.rounded-full")).not.toBeNull();
  });

  // Solid Glass sidebar markup (StatusGlyph / EllipsisText) is not ported.
  it.skip("renders a status glyph for working, accent dot for unread settled, and relative time for read settled threads", () => {
    const now = Date.now();
    useThreadsStore.setState({
      threads: [
        makeThread("t-work", "Working thread", {
          projectId: "p1",
          status: "working",
          updatedAt: now - 5 * 60_000,
        }),
        makeThread("t-unread", "Unread settled thread", {
          projectId: "p1",
          status: "settled",
          updatedAt: now - 10 * 60_000,
        }),
        makeThread("t-read", "Read settled thread", {
          projectId: "p1",
          status: "settled",
          updatedAt: now - 5 * 60_000,
        }),
      ],
      unreadIds: ["t-unread"],
    } as never);

    render(<Sidebar width={288} />);

    const workingLink = screen.getByText("Working thread").closest("a") as HTMLElement;
    const workingRight = workingLink.querySelector("span.ml-auto") as HTMLElement;
    expect(workingRight).not.toBeNull();
    const workingGlyph = workingRight.querySelector("[data-slot='status-glyph']");
    expect(workingGlyph).not.toBeNull();
    expect(workingGlyph).toHaveAttribute("data-activity", "running");

    const unreadLink = screen.getByText("Unread settled thread").closest("a") as HTMLElement;
    const unreadRight = unreadLink.querySelector("span.ml-auto") as HTMLElement;
    expect(unreadRight).not.toBeNull();
    expect(unreadRight).toHaveAttribute("aria-label", "Unread");
    expect(unreadRight).toHaveClass("bg-accent", "rounded-full");

    const readLink = screen.getByText("Read settled thread").closest("a") as HTMLElement;
    const readRight = readLink.querySelector("span.ml-auto") as HTMLElement;
    expect(readRight).not.toBeNull();
    expect(readRight).toHaveTextContent("5m");
  });

  it("renders footer navigation and a Pult update action", async () => {
    render(<Sidebar width={288} />);

    const settingsBtn = screen.getByRole("button", { name: /^settings$/i });
    const prsBtn = screen.getByRole("button", { name: /^pull requests$/i });
    const usageBtn = screen.getByRole("button", { name: /^usage$/i });
    const updateBtn = screen.getByRole("button", { name: /check for pult updates/i });

    await userEvent.click(settingsBtn);
    expect(navigate).toHaveBeenCalledWith(
      expect.objectContaining({ to: expect.stringMatching(/^\/settings/) }),
    );

    await userEvent.click(prsBtn);
    expect(navigate).toHaveBeenCalledWith({ to: "/pull-requests" });

    await userEvent.click(usageBtn);
    expect(navigate).toHaveBeenCalledWith({ to: "/usage" });

    expect(updateBtn).toHaveAttribute("title", "Check for Pult updates");
  });

  it("renders Search placeholder and icon-only footer buttons with tooltips", async () => {
    const user = userEvent.setup();
    render(<Sidebar width={288} />);

    const searchInput = screen.getByPlaceholderText("Search");
    expect(searchInput).toHaveAttribute("aria-label", "Search projects and threads");
    expect(searchInput).not.toHaveClass("border", "border-border-subtle");

    const footer = document.querySelector<HTMLElement>("aside footer");
    expect(footer).not.toBeNull();

    const footerButtons = [
      { name: /^settings$/i, label: /settings/i },
      { name: /^pull requests$/i, label: /pull requests/i },
      { name: /^usage$/i, label: /usage/i },
      { name: /check for pult updates/i, label: /check for pult updates/i },
    ];

    for (const entry of footerButtons) {
      const btn = within(footer!).getByRole("button", { name: entry.name });
      expect(btn.textContent?.trim()).toBe("");
      expect(btn.querySelector("svg")).not.toBeNull();

      await user.hover(btn);
      await waitFor(() => {
        expect(screen.getByRole("tooltip")).toHaveTextContent(entry.label);
      });
      await user.unhover(btn);
      await waitFor(() => {
        expect(screen.queryByRole("tooltip")).toBeNull();
      });
    }
  });

  it("opens project context menu with exact items and requires two-step Delete confirmation", async () => {
    render(<Sidebar width={288} />);

    const alphaRow = screen.getByText("Alpha").closest("[data-project-row]");
    expect(alphaRow).not.toBeNull();
    fireEvent.contextMenu(alphaRow!);

    expect(screen.getByRole("separator")).toBeInTheDocument();
    expect(screen.getAllByRole("menuitem").map((el) => el.textContent?.trim())).toEqual([
      "New thread",
      "Copy path",
      "Pin",
      "Project settings",
      "Delete",
    ]);

    fireEvent.click(screen.getByRole("menuitem", { name: "Delete" }));
    expect(projectsDelete).not.toHaveBeenCalled();
    const confirmItem = screen.getByRole("menuitem", { name: /confirm delete/i });
    expect(confirmItem).toBeVisible();

    fireEvent.click(confirmItem);
    await waitFor(() => expect(projectsDelete).toHaveBeenCalledWith(alpha.id));
  });

  it("opens thread context menu with exact items and dispatches store and clipboard actions", async () => {
    const pinSpy = vi.spyOn(useThreadsStore.getState(), "setThreadPinned");
    const statusSpy = vi.spyOn(useThreadsStore.getState(), "setThreadStatus");
    const unreadSpy = vi.spyOn(useThreadsStore.getState(), "markUnread");

    render(<Sidebar width={288} />);

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    expect(screen.getByRole("separator")).toBeInTheDocument();
    expect(screen.getAllByRole("menuitem").map((el) => el.textContent?.trim())).toEqual([
      "Pin",
      "Settle",
      "Snooze",
      "Rename",
      "Mark unread",
      "Copy path",
      "Project settings",
      "Archive",
      "Delete",
    ]);

    fireEvent.click(screen.getByRole("menuitem", { name: "Pin" }));
    expect(pinSpy).toHaveBeenCalledWith("t2", true);

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Settle" }));
    expect(statusSpy).toHaveBeenCalledWith("t2", "settled");

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Snooze" }));
    expect(statusSpy).toHaveBeenCalledWith("t2", "snoozed");

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Archive" }));
    expect(statusSpy).toHaveBeenCalledWith("t2", "archived");

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Mark unread" }));
    expect(unreadSpy).toHaveBeenCalledWith("t2", true);

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    fireEvent.click(screen.getByRole("menuitem", { name: "Copy path" }));
    expect(writeText).toHaveBeenCalledWith(beta.rootPath);
  });

  it("disables Project settings in thread context menu when projectId is null", () => {
    render(<Sidebar width={288} />);

    fireEvent.contextMenu(screen.getByText("Standalone note"));
    expect(screen.getByRole("menuitem", { name: "Project settings" })).toBeDisabled();
  });

  it("closes context menu on Escape without calling runsCancel", () => {
    const runningRun: Run = {
      id: "r1",
      threadId: "t2",
      idx: 0,
      status: "running",
      instanceId: "mock",
      startedAt: 0,
    };
    useRunsStore.getState().registerRun(runningRun);

    render(
      <>
        <Sidebar width={288} />
        <Composer threadId="t2" />
      </>,
    );

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    expect(screen.getByRole("menu")).toBeVisible();

    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu")).toBeNull();
    expect(runsCancel).not.toHaveBeenCalled();
  });

  it("selects the next menu item with ArrowDown + Enter", () => {
    const statusSpy = vi.spyOn(useThreadsStore.getState(), "setThreadStatus");

    render(<Sidebar width={288} />);

    fireEvent.contextMenu(screen.getByText("Refactor sidebar"));
    const menu = screen.getByRole("menu");
    fireEvent.keyDown(document.activeElement ?? menu, { key: "ArrowDown" });
    fireEvent.keyDown(document.activeElement ?? menu, { key: "Enter" });

    expect(statusSpy).toHaveBeenCalledWith("t2", "settled");
  });

  // Solid Glass ellipsis component is not ported.
  it.skip("ends long project and thread names in an ellipsis while keeping the full accessible name", () => {
    const longProjectName = "Very Long Project Workspace Name Alpha";
    const longThreadTitle = "Investigate long sidebar truncation behavior across panels";
    useProjectsStore.setState({
      projects: [makeProject("p-long", longProjectName)],
    });
    useThreadsStore.setState({
      threads: [makeThread("t-long", longThreadTitle, { projectId: "p-long" })],
    });

    render(<Sidebar width={288} />);

    const projectSpan = screen.getByText(longProjectName);
    expect(projectSpan.tagName).toBe("SPAN");
    expect(projectSpan).toHaveClass("truncate", "block", "min-w-0");
    expect(projectSpan).not.toHaveClass("fade-truncate");
    expect(projectSpan.textContent).toBe(longProjectName);
    expect(screen.getByRole("button", { name: new RegExp(longProjectName) })).toBeInTheDocument();

    const threadSpan = screen.getByText(longThreadTitle);
    expect(threadSpan.tagName).toBe("SPAN");
    expect(threadSpan).toHaveClass("truncate", "block", "min-w-0");
    expect(threadSpan).not.toHaveClass("fade-truncate");
    expect(threadSpan.textContent).toBe(longThreadTitle);
    expect(screen.getByRole("link", { name: new RegExp(longThreadTitle) })).toBeInTheDocument();
  });
});

describe("Sidebar branding", () => {
  beforeEach(() => {
    navigate.mockReset().mockResolvedValue(undefined);
    useProjectsStore.setState({ projects: [], selectedProjectId: null, loaded: true });
    useThreadsStore.setState({
      threads: [],
      activeThreadId: null,
      loaded: true,
      unreadIds: [],
    } as never);
    useUiStore.setState({
      sidebarOpen: true,
      rightPanelOpen: false,
      collapsedProjects: [],
      instances: [],
      selectedInstanceId: null,
      paletteOpen: false,
    });
  });

  it("renders the sole pult brand header label and PultLogo with no Settings gear in top chrome", () => {
    const { container } = render(<Sidebar width={288} />);

    const aside = container.querySelector("aside");
    expect(aside).not.toBeNull();

    const logos = aside!.querySelectorAll('svg[aria-label="Pult"]');
    expect(logos).toHaveLength(1);
    const logo = logos[0]!;
    expect(logo).toHaveClass("h-6", "w-6");
    expect(logo).not.toHaveAttribute("transform");
    expect(logo.outerHTML).not.toMatch(/skewX/i);

    const labels = screen.getAllByText("Pult");
    expect(labels).toHaveLength(1);
    expect(labels[0]).toHaveClass("font-normal");
    expect(labels[0]!.parentElement).toHaveClass("gap-1");

    const topChrome = logo.closest("aside")!.firstElementChild;
    expect(topChrome).not.toBeNull();
    expect(topChrome).toHaveClass("h-10");
    expect(topChrome!.querySelector('button[aria-label*="settings" i]')).toBeNull();
  });
});
