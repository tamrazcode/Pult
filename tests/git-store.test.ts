import { beforeEach, describe, expect, it, vi } from "vitest";
import type * as IpcModule from "../src/lib/ipc";
import type { DiffFile, GitDiffSummary, GitStatus } from "../src/lib/types";

const { gitGhAvailable, gitStatus, gitDiffSummary, gitDiffFile } = vi.hoisted(() => ({
  gitGhAvailable: vi.fn(async (): Promise<boolean> => true),
  gitStatus: vi.fn(async (): Promise<unknown> => ({})),
  gitDiffSummary: vi.fn(async (): Promise<unknown> => ({ base: null, files: [] })),
  gitDiffFile: vi.fn<typeof IpcModule.gitDiffFile>(),
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return { ...actual, gitGhAvailable, gitStatus, gitDiffSummary, gitDiffFile };
});

import { scheduleGitRefresh, useGitStore } from "../src/stores/git";
import { useThreadsStore } from "../src/stores/threads";

describe("git store gh availability", () => {
  beforeEach(() => {
    gitGhAvailable.mockReset().mockResolvedValue(true);
    useGitStore.setState({ ghAvailable: false, ghLoaded: false });
  });

  it("retries after a failed probe and caches the eventual success", async () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      gitGhAvailable.mockRejectedValueOnce(new Error("ipc down"));

      await useGitStore.getState().loadGhAvailability();
      expect(useGitStore.getState().ghLoaded).toBe(false);
      expect(useGitStore.getState().ghAvailable).toBe(false);

      await useGitStore.getState().loadGhAvailability();
      expect(gitGhAvailable).toHaveBeenCalledTimes(2);
      expect(useGitStore.getState().ghLoaded).toBe(true);
      expect(useGitStore.getState().ghAvailable).toBe(true);
    } finally {
      consoleError.mockRestore();
    }
  });

  it("shares one in-flight probe between parallel callers", async () => {
    let resolveProbe: (available: boolean) => void = () => {};
    gitGhAvailable.mockReturnValueOnce(
      new Promise<boolean>((resolve) => {
        resolveProbe = resolve;
      }),
    );

    const first = useGitStore.getState().loadGhAvailability();
    const second = useGitStore.getState().loadGhAvailability();
    expect(gitGhAvailable).toHaveBeenCalledTimes(1);

    resolveProbe(true);
    await Promise.all([first, second]);
    expect(useGitStore.getState().ghLoaded).toBe(true);
    expect(useGitStore.getState().ghAvailable).toBe(true);
  });
});

describe("git store thread cleanup", () => {
  beforeEach(() => {
    gitStatus.mockReset().mockResolvedValue({});
    gitDiffSummary.mockReset().mockResolvedValue({ base: null, files: [] });
    useGitStore.setState({ byThread: {} });
  });

  it("clearThread cancels that thread's queued refresh and leaves others queued", async () => {
    vi.useFakeTimers();
    try {
      scheduleGitRefresh("a", 100);
      scheduleGitRefresh("b", 100);

      useGitStore.getState().clearThread("a");
      await vi.advanceTimersByTimeAsync(200);

      expect(gitStatus).not.toHaveBeenCalledWith("a");
      expect(gitStatus).toHaveBeenCalledWith("b");
    } finally {
      vi.useRealTimers();
    }
  });

  it("removeThread cancels the deleted thread's pending refresh", async () => {
    vi.useFakeTimers();
    try {
      scheduleGitRefresh("a", 100);
      useThreadsStore.setState({ threads: [], activeThreadId: null, loaded: true });

      useThreadsStore.getState().removeThread("a");
      await vi.advanceTimersByTimeAsync(200);

      expect(gitStatus).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("evicts only patch bodies and prevents a late file response from reviving them", async () => {
    const metadata = {
      path: "src/entry.ts",
      added: 1,
      removed: 0,
      binary: false,
      status: "modified",
    };
    const file: DiffFile = { ...metadata, raw: "@@ body" };
    const summary: GitDiffSummary = {
      repoRoot: "repo",
      base: "HEAD",
      totalAdded: 1,
      totalRemoved: 0,
      files: [{ ...metadata, patchHash: "patch" }],
    };
    gitDiffSummary.mockResolvedValueOnce(summary);
    gitDiffFile.mockReset();
    let finishPatch!: (value: DiffFile) => void;
    gitDiffFile.mockReturnValueOnce(new Promise((resolve) => (finishPatch = resolve)));

    const git = useGitStore.getState();
    await git.refresh("cold");
    git.setCommitMessage("cold", "Uncommitted draft");
    git.toggleReviewed("cold", file.path, "patch");
    useGitStore.setState(({ byThread }) => ({
      byThread: {
        ...byThread,
        cold: {
          ...byThread.cold,
          restoreBackupId: "restore-previous",
          activeCheckpoint: {
            runId: "old-run",
            diff: summary,
            filePatches: { [file.path]: { loading: false, file } },
            loading: false,
            error: null,
          },
        },
      },
    }));

    const loading = git.loadFileDiff("cold", file.path);
    git.evictThreadPatches("cold");
    finishPatch(file);
    await loading;

    const cold = useGitStore.getState().byThread.cold;
    expect(cold.filePatches).toEqual({});
    expect(cold.activeCheckpoint).toMatchObject({ runId: "old-run", filePatches: {} });
    expect(cold.diff).toBe(summary);
    expect(cold.commitMessage).toBe("Uncommitted draft");
    expect(cold.reviewed[file.path]).toBe("patch");
    expect(cold.restoreBackupId).toBe("restore-previous");
    gitDiffFile.mockReturnValueOnce(new Promise((resolve) => (finishPatch = resolve)));
    const retry = git.loadFileDiff("cold", file.path);
    gitDiffSummary.mockResolvedValueOnce(summary);
    await git.refresh("cold");
    expect(useGitStore.getState().byThread.cold.filePatches[file.path]?.loading).toBe(true);
    finishPatch(file);
    await retry;
    expect(useGitStore.getState().byThread.cold.filePatches[file.path]?.file).toBe(file);
  });

  it("ignores a stale in-flight refresh response superseded by a newer refresh", async () => {
    let resolveFirstStatus!: (value: GitStatus) => void;
    let resolveFirstDiff!: (value: GitDiffSummary) => void;
    let resolveSecondStatus!: (value: GitStatus) => void;
    let resolveSecondDiff!: (value: GitDiffSummary) => void;

    gitStatus
      .mockReturnValueOnce(new Promise((resolve) => (resolveFirstStatus = resolve)))
      .mockReturnValueOnce(new Promise((resolve) => (resolveSecondStatus = resolve)));
    gitDiffSummary
      .mockReturnValueOnce(new Promise((resolve) => (resolveFirstDiff = resolve)))
      .mockReturnValueOnce(new Promise((resolve) => (resolveSecondDiff = resolve)));

    const first = useGitStore.getState().refresh("r-race");
    const second = useGitStore.getState().refresh("r-race");

    resolveSecondStatus({
      repoRoot: "/repo",
      branch: "feature",
      upstream: null,
      ahead: 0,
      behind: 0,
      entries: [],
    });
    resolveSecondDiff({
      repoRoot: "/repo",
      base: "HEAD",
      totalAdded: 2,
      totalRemoved: 0,
      files: [],
    });
    await second;

    resolveFirstStatus({
      repoRoot: "/repo",
      branch: "stale",
      upstream: null,
      ahead: 0,
      behind: 0,
      entries: [],
    });
    resolveFirstDiff({
      repoRoot: "/repo",
      base: "HEAD",
      totalAdded: 99,
      totalRemoved: 0,
      files: [],
    });
    await first;

    const entry = useGitStore.getState().byThread["r-race"];
    expect(entry.status?.branch).toBe("feature");
    expect(entry.diff?.totalAdded).toBe(2);
    expect(entry.loading).toBe(false);
  });

  it("drops late in-flight refresh results after clearThread", async () => {
    let resolveStatus!: (value: GitStatus) => void;
    let resolveDiff!: (value: GitDiffSummary) => void;
    gitStatus.mockReturnValueOnce(new Promise((resolve) => (resolveStatus = resolve)));
    gitDiffSummary.mockReturnValueOnce(new Promise((resolve) => (resolveDiff = resolve)));

    const pending = useGitStore.getState().refresh("r-del");
    useGitStore.getState().clearThread("r-del");

    resolveStatus({
      repoRoot: "/repo",
      branch: "zombie",
      upstream: null,
      ahead: 0,
      behind: 0,
      entries: [],
    });
    resolveDiff({
      repoRoot: "/repo",
      base: "HEAD",
      totalAdded: 1,
      totalRemoved: 0,
      files: [],
    });
    await pending;

    expect(useGitStore.getState().byThread["r-del"]).toBeUndefined();
  });
});
