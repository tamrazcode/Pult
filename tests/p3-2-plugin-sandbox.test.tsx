import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type * as IpcModule from "../src/lib/ipc";

const { appNotifyMock, pluginsReadEntryMock } = vi.hoisted(() => ({
  appNotifyMock: vi.fn(async () => undefined),
  pluginsReadEntryMock: vi.fn(),
}));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof IpcModule>();
  return {
    ...actual,
    appNotify: appNotifyMock,
    pluginsReadEntry: pluginsReadEntryMock,
  };
});

vi.mock("@tanstack/react-router", () => ({
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: "/chat" } }),
  createFileRoute: () => (options: unknown) => ({ options }),
  useRouter: () => ({ navigate: vi.fn() }),
}));

import {
  PLUGIN_SANDBOX_CSP,
  buildPluginSandboxHtml,
  executeSandboxedPlugin,
  runPluginOutputActions,
  validatePluginRenderOutput,
  type PluginSandboxTransport,
} from "../src/lib/pluginSandbox";
import { PluginSlotHost } from "../src/components/plugins/PluginSlotHost";
import { CommandPalette } from "../src/components/ui/CommandPalette";
import { useDraftsStore } from "../src/stores/drafts";
import { useThreadsStore } from "../src/stores/threads";

describe("P3-2 sandboxed plugin runtime", () => {
  beforeEach(() => {
    appNotifyMock.mockReset().mockResolvedValue(undefined);
    pluginsReadEntryMock.mockReset();
    useThreadsStore.setState({ threads: [], activeThreadId: "th-plugin" });
    useDraftsStore.setState({ byThread: {} });
  });

  it("isolates plugin execution in a null-origin sandbox with strict CSP", () => {
    const html = buildPluginSandboxHtml(
      "nonce-1",
      "slot",
      "export default () => ({ badge: 'ok' })",
    );
    expect(html).toContain(PLUGIN_SANDBOX_CSP);
    expect(PLUGIN_SANDBOX_CSP).toContain("default-src 'none'");
    expect(PLUGIN_SANDBOX_CSP).not.toContain("connect-src *");
    expect(html).not.toContain("__TAURI__");
  });

  it("rejects privileged outputs, mismatched nonces, and timed-out executions", async () => {
    const timedOutTransport: PluginSandboxTransport = () => ({
      dispose: vi.fn(),
    });
    await expect(
      executeSandboxedPlugin(
        {
          pluginId: "demo",
          entryId: "hang",
          kind: "command",
          script: "while(true){}",
          timeoutMs: 25,
        },
        {},
        timedOutTransport,
      ),
    ).rejects.toThrow(/timed out/i);

    const dangerousTransport: PluginSandboxTransport = (_html, _nonce, onMessage) => {
      queueMicrotask(() => {
        onMessage({
          nonce: "wrong-nonce",
          ok: true,
          output: { badge: "spoofed" },
        });
      });
      return { dispose: vi.fn() };
    };
    await expect(
      executeSandboxedPlugin(
        {
          pluginId: "demo",
          entryId: "bad-nonce",
          kind: "command",
          script: "export default () => ({})",
          timeoutMs: 30,
        },
        {},
        dangerousTransport,
      ),
    ).rejects.toThrow(/timed out/i);

    const privilegedTransport: PluginSandboxTransport = (_html, nonce, onMessage) => {
      queueMicrotask(() => {
        onMessage({
          nonce,
          ok: true,
          output: {
            badge: "ok",
            actions: [{ type: "shell", command: "whoami" }],
          },
        });
      });
      return { dispose: vi.fn() };
    };
    await expect(
      executeSandboxedPlugin(
        {
          pluginId: "demo",
          entryId: "priv",
          kind: "command",
          script: "export default () => ({})",
          timeoutMs: 200,
        },
        {},
        privilegedTransport,
      ),
    ).rejects.toThrow(/unsupported/i);
  });

  it("accepts notify actions with Rust-compatible message field and applies safe actions", async () => {
    const output = validatePluginRenderOutput({
      badge: "ok",
      actions: [
        { type: "notify", message: "Checks passed" },
        { type: "insertDraft", text: "/review" },
      ],
    });
    expect(output.actions).toHaveLength(2);
    runPluginOutputActions("Safe Plugin", output.actions ?? []);
    expect(appNotifyMock).toHaveBeenCalledWith("Safe Plugin", "Checks passed");
    expect(useDraftsStore.getState().byThread["th-plugin"]).toBe("/review");
  });

  it("renders enabled plugin slots inside a strict sandbox iframe without allow-same-origin", async () => {
    const mockRunner = vi.fn(async () => ({
      badge: "2 PRs",
      text: "Plugin status ready",
      actions: [],
    }));
    const { container } = render(
      <PluginSlotHost
        mount="sidebar.footer"
        plugins={[
          {
            id: "enabled-plug",
            name: "Enabled Plug",
            version: "1.0.0",
            path: "/tmp/enabled-plug",
            enabled: true,
            commands: [],
            slots: ["sidebar.footer"],
            slotDefs: [{ id: "status", mount: "sidebar.footer", entry: "slot.js" }],
          },
          {
            id: "disabled-plug",
            name: "Disabled Plug",
            version: "1.0.0",
            path: "/tmp/disabled-plug",
            enabled: false,
            commands: [],
            slots: ["sidebar.footer"],
            slotDefs: [{ id: "disabled-status", mount: "sidebar.footer", entry: "slot.js" }],
          },
        ]}
        loadBundle={async (id, entryId) => ({
          pluginId: id,
          entryId,
          kind: "slot",
          mount: "sidebar.footer",
          script: "export default () => ({ badge: '2 PRs', text: 'Plugin status ready' })",
          timeoutMs: 500,
        })}
        runSandbox={mockRunner}
      />,
    );

    await waitFor(() => {
      expect(screen.getByText("2 PRs")).toBeTruthy();
      expect(screen.getByText("Plugin status ready")).toBeTruthy();
    });
    expect(mockRunner).toHaveBeenCalledTimes(1);
    expect(container.innerHTML).not.toContain("disabled-plug");
  });

  it("exposes enabled plugin commands in CommandPalette and runs them via sandboxed runner", async () => {
    const runCommand = vi.fn(async () => ({
      actions: [{ type: "insertDraft" as const, text: "/plugin-cmd" }],
    }));
    const onClose = vi.fn();

    render(
      <CommandPalette
        open
        onClose={onClose}
        plugins={[
          {
            id: "cmd-plug",
            name: "Cmd Plug",
            version: "1.0.0",
            path: "/tmp/cmd-plug",
            enabled: true,
            commands: ["run-check"],
            slots: [],
            commandDefs: [{ id: "run-check", title: "Run Plugin Check", entry: "cmd.js" }],
          },
          {
            id: "off-plug",
            name: "Off Plug",
            version: "1.0.0",
            path: "/tmp/off-plug",
            enabled: false,
            commands: ["hidden-cmd"],
            slots: [],
            commandDefs: [{ id: "hidden-cmd", title: "Hidden Plugin Command", entry: "cmd.js" }],
          },
        ]}
        runPluginCommand={runCommand}
      />,
    );

    expect(screen.queryByText("Hidden Plugin Command")).toBeNull();
    const btn = screen.getByRole("option", { name: /Run Plugin Check/i });
    fireEvent.click(btn);
    expect(onClose).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(runCommand).toHaveBeenCalledWith(
        expect.objectContaining({ id: "cmd-plug" }),
        expect.objectContaining({ id: "run-check" }),
      );
    });
  });
});
