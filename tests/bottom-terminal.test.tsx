import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("../src/components/terminal/TerminalPanel", () => ({
  TerminalPanel: ({ threadId }: { threadId: string | null }) => (
    <div data-testid="terminal-panel">{threadId ?? "none"}</div>
  ),
}));
vi.mock("../src/components/files/FilesPanel", () => ({
  FilesPanel: () => <div data-testid="files-panel" />,
}));
vi.mock("../src/components/browser/BrowserPanel", () => ({
  BrowserPanel: () => <div data-testid="browser-panel" />,
}));
vi.mock("../src/components/git/PullRequestsList", () => ({
  PullRequestsList: () => <div data-testid="pr-panel" />,
}));
vi.mock("../src/components/diff/DiffPanel", () => ({
  DiffPanel: () => <div data-testid="diff-panel" />,
}));

import { BottomTerminalDrawer } from "../src/components/terminal/BottomTerminalDrawer";
import { RightPanel } from "../src/components/layout/RightPanel";
import { STATIC_COMMANDS } from "../src/lib/commands";
import { useUiStore } from "../src/stores/ui";

describe("bottom terminal", () => {
  beforeEach(() => {
    useUiStore.setState({
      bottomTerminalOpen: false,
      rightPanelOpen: false,
      rightPanelTab: "none",
    });
  });

  it("toggles and explicitly sets the drawer state", () => {
    expect(useUiStore.getState().bottomTerminalOpen).toBe(false);

    useUiStore.getState().toggleBottomTerminal();
    expect(useUiStore.getState().bottomTerminalOpen).toBe(true);

    useUiStore.getState().toggleBottomTerminal();
    expect(useUiStore.getState().bottomTerminalOpen).toBe(false);

    useUiStore.getState().setBottomTerminalOpen(true);
    expect(useUiStore.getState().bottomTerminalOpen).toBe(true);
  });

  it("registers the view.bottomTerminal command on Mod+`", () => {
    const command = STATIC_COMMANDS.find((candidate) => candidate.id === "view.bottomTerminal");
    expect(command).toBeDefined();
    expect(command?.defaultBinding).toBe("Mod+`");
    expect(command?.titleKey).toBe("common.commands.toggleBottomTerminal");

    command!.run({ navigate: () => {} });
    expect(useUiStore.getState().bottomTerminalOpen).toBe(true);
  });

  it("renders nothing while closed", () => {
    const { container } = render(<BottomTerminalDrawer threadId="t1" />);
    expect(container).toBeEmptyDOMElement();
  });

  it("renders the terminal body and closes from the header", async () => {
    useUiStore.setState({ bottomTerminalOpen: true });
    render(<BottomTerminalDrawer threadId="t1" />);

    expect(screen.getByText("Bottom terminal")).toBeTruthy();
    expect(await screen.findByTestId("terminal-panel")).toHaveTextContent("t1");

    fireEvent.click(screen.getByRole("button", { name: "Hide bottom terminal" }));
    expect(useUiStore.getState().bottomTerminalOpen).toBe(false);
  });

  it("keeps BottomTerminalDrawer and RightPanel Terminal mutually exclusive", () => {
    useUiStore.getState().setRightPanelTab("terminal");
    expect(useUiStore.getState().rightPanelOpen).toBe(true);
    expect(useUiStore.getState().rightPanelTab).toBe("terminal");

    useUiStore.getState().toggleBottomTerminal();
    expect(useUiStore.getState().bottomTerminalOpen).toBe(true);
    expect(useUiStore.getState().rightPanelTab).toBe("none");
    expect(useUiStore.getState().rightPanelOpen).toBe(false);

    useUiStore.getState().setRightPanelTab("terminal");
    expect(useUiStore.getState().rightPanelTab).toBe("terminal");
    expect(useUiStore.getState().rightPanelOpen).toBe(true);
    expect(useUiStore.getState().bottomTerminalOpen).toBe(false);

    useUiStore.getState().toggleRightPanel();
    expect(useUiStore.getState().rightPanelOpen).toBe(false);
    useUiStore.getState().setBottomTerminalOpen(true);
    useUiStore.getState().toggleRightPanel();
    expect(useUiStore.getState().rightPanelOpen).toBe(true);
    expect(useUiStore.getState().bottomTerminalOpen).toBe(false);

    useUiStore.getState().setRightPanelTab("diff");
    useUiStore.getState().setBottomTerminalOpen(true);
    expect(useUiStore.getState().bottomTerminalOpen).toBe(true);
    expect(useUiStore.getState().rightPanelOpen).toBe(true);
    expect(useUiStore.getState().rightPanelTab).toBe("diff");
  });

  it("never mounts two TerminalPanel instances across BottomTerminalDrawer and hidden RightPanel", async () => {
    useUiStore.setState({
      rightPanelOpen: false,
      rightPanelTab: "terminal",
      bottomTerminalOpen: false,
    });

    const view = render(
      <>
        <BottomTerminalDrawer threadId="t1" />
        <RightPanel width={420} />
      </>,
    );

    expect(screen.queryAllByTestId("terminal-panel")).toHaveLength(0);

    fireEvent.keyDown(window, { key: "Enter", metaKey: false });
    useUiStore.getState().setBottomTerminalOpen(true);
    view.rerender(
      <>
        <BottomTerminalDrawer threadId="t1" />
        <RightPanel width={420} />
      </>,
    );
    await waitFor(() => {
      expect(screen.queryAllByTestId("terminal-panel")).toHaveLength(1);
    });
  });
});
