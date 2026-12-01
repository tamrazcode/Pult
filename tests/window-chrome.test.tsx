import { beforeEach, describe, expect, it, vi } from "vitest";
import { render, screen, within } from "@testing-library/react";
import {
  AppChromeProvider,
  AppTopBar,
  HeaderContent,
  RouteHeader,
} from "../src/components/layout/WindowChrome";
import { useUiStore } from "../src/stores/ui";

vi.mock("../src/lib/tauri", () => ({
  isTauri: () => false,
}));

describe("app top bar chrome", () => {
  beforeEach(() => {
    useUiStore.setState({
      sidebarOpen: true,
      rightPanelOpen: false,
      projectWidgetOpen: false,
    });
  });

  it("renders the legacy inline header when no chrome provider exists", () => {
    render(
      <HeaderContent>
        <h1>Thread title</h1>
      </HeaderContent>,
    );

    expect(screen.getByRole("banner")).toBeVisible();
    expect(screen.getByRole("heading", { name: "Thread title" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Toggle right panel" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Toggle project info" })).toBeVisible();
  });

  it("portals header content and panel toggles into the single app bar", async () => {
    render(
      <AppChromeProvider enabled>
        <AppTopBar />
        <HeaderContent>
          <h1>Thread title</h1>
        </HeaderContent>
      </AppChromeProvider>,
    );

    const bar = document.querySelector<HTMLElement>("[data-app-top-bar]");
    expect(bar).not.toBeNull();
    expect(await within(bar!).findByRole("heading", { name: "Thread title" })).toBeVisible();
    expect(within(bar!).getByRole("button", { name: "Toggle right panel" })).toBeVisible();
    expect(document.querySelectorAll("header")).toHaveLength(1);
  });

  it("keeps hidePanels effective in the app bar", async () => {
    render(
      <AppChromeProvider enabled>
        <AppTopBar />
        <RouteHeader title="Welcome" hidePanels />
      </AppChromeProvider>,
    );

    expect(await screen.findByRole("heading", { name: "Welcome" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "Toggle right panel" })).toBeNull();
  });

  it("shows the sidebar toggle in the bar only while the sidebar is closed", () => {
    useUiStore.setState({ sidebarOpen: false });
    const { rerender } = render(
      <AppChromeProvider enabled>
        <AppTopBar />
      </AppChromeProvider>,
    );
    expect(screen.getByRole("button", { name: "Toggle sidebar" })).toBeVisible();

    useUiStore.setState({ sidebarOpen: true });
    rerender(
      <AppChromeProvider enabled>
        <AppTopBar />
      </AppChromeProvider>,
    );
    expect(screen.queryByRole("button", { name: "Toggle sidebar" })).toBeNull();
  });

  it("renders RouteHeader title, subtitle, and actions inline without a provider", () => {
    render(
      <RouteHeader
        title="Settings"
        subtitle="General"
        actions={
          <button type="button" aria-label="Route action">
            Act
          </button>
        }
      />,
    );

    const banner = screen.getByRole("banner");
    expect(within(banner).getByRole("heading", { name: "Settings" })).toBeVisible();
    expect(within(banner).getByText("General")).toBeVisible();
    expect(within(banner).getByRole("button", { name: "Route action" })).toBeVisible();
  });
});
