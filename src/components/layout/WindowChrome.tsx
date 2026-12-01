import { createContext, useContext, useEffect, useMemo, useState } from "react";
import type { ReactElement, ReactNode } from "react";
import { createPortal } from "react-dom";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Copy, Minus, PanelLeft, PanelRight, Square, X } from "lucide-react";
import { isTauri } from "../../lib/tauri";
import { useT } from "../../lib/i18n";
import { useUiStore } from "../../stores/ui";

/** The page-with-lines mark for the chat project widget. */
export function PageIcon() {
  return (
    <svg
      width="15"
      height="15"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="4" y="3" width="16" height="18" rx="2" />
      <path d="M8 9h8M8 13h8" />
    </svg>
  );
}

/** Sidebar toggle, rendered where the sidebar itself is not. */
export function SidebarToggleButton(): ReactElement {
  const t = useT();
  const sidebarOpen = useUiStore((s) => s.sidebarOpen);
  const toggleSidebar = useUiStore((s) => s.toggleSidebar);
  return (
    <HeaderToggle
      active={sidebarOpen}
      onClick={toggleSidebar}
      label={t("sidebar.toggle")}
      icon={<PanelLeft size={15} />}
    />
  );
}

/** Panel toggles live in each route's single header (T3-style chrome). */
export function PanelToggleButtons({
  includeSidebar = false,
}: {
  includeSidebar?: boolean;
} = {}): ReactElement {
  const rightPanelOpen = useUiStore((s) => s.rightPanelOpen);
  const projectWidgetOpen = useUiStore((s) => s.projectWidgetOpen);
  const toggleRightPanel = useUiStore((s) => s.toggleRightPanel);
  const toggleProjectWidget = useUiStore((s) => s.toggleProjectWidget);
  const t = useT();

  return (
    <>
      {includeSidebar && <SidebarToggleButton />}
      <HeaderToggle
        active={projectWidgetOpen && !rightPanelOpen}
        onClick={toggleProjectWidget}
        label={t("sidebar.toggleProjectInfo")}
        icon={<PageIcon />}
      />
      <HeaderToggle
        active={rightPanelOpen}
        onClick={toggleRightPanel}
        label={t("sidebar.toggleRightPanel")}
        icon={<PanelRight size={15} />}
      />
    </>
  );
}

function HeaderToggle({
  active,
  onClick,
  label,
  icon,
}: {
  active: boolean;
  onClick: () => void;
  label: string;
  icon: ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={label}
      aria-label={label}
      aria-pressed={active}
      className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-(--radius-sm) transition-colors duration-150 ${
        active
          ? "bg-active text-text-primary"
          : "text-text-tertiary hover:bg-hover hover:text-text-secondary"
      }`}
    >
      {icon}
    </button>
  );
}

type AppChromeState = {
  enabled: boolean;
  target: HTMLElement | null;
  setTarget: (node: HTMLElement | null) => void;
};

const AppChromeContext = createContext<AppChromeState | null>(null);

/**
 * Owns the app top bar and its slot. Route headers portal their content into
 * the bar when it is enabled; standalone renders (tests, onboarding) fall back
 * to the legacy in-card header.
 */
export function AppChromeProvider({
  enabled,
  children,
}: {
  enabled: boolean;
  children: ReactNode;
}): ReactElement {
  const [target, setTarget] = useState<HTMLElement | null>(null);
  const value = useMemo(() => ({ enabled, target, setTarget }), [enabled, target]);
  return <AppChromeContext.Provider value={value}>{children}</AppChromeContext.Provider>;
}

/** The single top chrome strip above the workspace island (Antigravity-style). */
export function AppTopBar(): ReactElement {
  const sidebarOpen = useUiStore((s) => s.sidebarOpen);
  const rightPanelOpen = useUiStore((s) => s.rightPanelOpen);
  const setTarget = useContext(AppChromeContext)?.setTarget;
  return (
    <header
      data-app-top-bar
      data-tauri-drag-region
      className={`flex h-10 shrink-0 select-none items-center gap-2 bg-shell pl-3 ${
        isTauri() && !rightPanelOpen ? "pr-[136px]" : "pr-3"
      }`}
    >
      {!sidebarOpen && <SidebarToggleButton />}
      <div
        id="app-top-bar-slot"
        ref={setTarget}
        data-tauri-drag-region
        className="flex min-w-0 flex-1 items-center gap-2"
      />
      <PanelToggleButtons />
    </header>
  );
}

/**
 * Header chrome shared by the chat and route headers: one <header> in the app
 * top bar, or the legacy in-card header when the bar is absent/disabled.
 */
export function HeaderContent({
  children,
  hidePanels = false,
}: {
  children: ReactNode;
  hidePanels?: boolean;
}): ReactNode {
  const chrome = useContext(AppChromeContext);
  const sidebarOpen = useUiStore((s) => s.sidebarOpen);
  const rightPanelOpen = useUiStore((s) => s.rightPanelOpen);

  if (chrome?.enabled) {
    if (!chrome.target) return null;
    return createPortal(
      <div
        data-tauri-drag-region
        className="group/header relative flex min-w-0 flex-1 items-center gap-2 select-none"
      >
        {children}
      </div>,
      chrome.target,
    );
  }

  return (
    <header
      data-tauri-drag-region
      className={`group/header relative flex h-10 shrink-0 select-none items-center gap-2 bg-canvas pl-4 ${
        isTauri() && !rightPanelOpen ? "pr-[136px]" : "pr-3"
      }`}
    >
      {!sidebarOpen && <SidebarToggleButton />}
      {children}
      {!hidePanels && <PanelToggleButtons />}
      {chrome === null && <WindowControls />}
    </header>
  );
}

/** Native window buttons are only meaningful inside the Tauri shell. */
export function WindowControls(): ReactElement | null {
  return isTauri() ? <TauriWindowControls /> : null;
}

function TauriWindowControls() {
  const t = useT();
  const [maximized, setMaximized] = useState(false);
  const [win] = useState(() => {
    try {
      return getCurrentWindow();
    } catch {
      // Test shells can report isTauri without Tauri internals; hide chrome.
      return null;
    }
  });

  useEffect(() => {
    if (!win) return;
    const unlistenPromise = win.onResized(async () => {
      try {
        setMaximized(await win.isMaximized());
      } catch {
        /* window gone */
      }
    });
    return () => {
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [win]);

  if (!win) return null;

  const base =
    "flex h-10 w-11 shrink-0 items-center justify-center text-text-secondary transition-colors duration-150";
  return (
    <div className="fixed top-2 right-2 z-50 flex h-10 items-center overflow-clip rounded-tr-(--radius-lg) bg-transparent pl-1">
      <button
        type="button"
        aria-label={t("sidebar.minimizeWindow")}
        className={`${base} hover:bg-hover`}
        onClick={() => void win.minimize()}
      >
        <Minus size={15} />
      </button>
      <button
        type="button"
        aria-label={maximized ? t("sidebar.restoreWindow") : t("sidebar.maximizeWindow")}
        className={`${base} hover:bg-hover`}
        onClick={() => void win.toggleMaximize()}
      >
        {maximized ? <Copy size={13} /> : <Square size={12} />}
      </button>
      <button
        type="button"
        aria-label={t("sidebar.closeWindow")}
        className={`${base} hover:bg-danger hover:text-white`}
        onClick={() => void win.close()}
      >
        <X size={16} />
      </button>
    </div>
  );
}

/** One header for routes without a thread (settings, usage, welcome). */
export function RouteHeader({
  title,
  subtitle,
  actions,
  hidePanels = false,
}: {
  title: string;
  subtitle?: string;
  actions?: ReactNode;
  hidePanels?: boolean;
}): ReactElement {
  return (
    <HeaderContent hidePanels={hidePanels}>
      <h1 className="shrink-0 truncate text-base font-medium text-text-primary">{title}</h1>
      {subtitle && (
        <>
          <span aria-hidden className="shrink-0 text-text-tertiary">
            /
          </span>
          <span className="truncate text-sm text-text-secondary">{subtitle}</span>
        </>
      )}
      <div data-tauri-drag-region className="min-w-2 flex-1" />
      {actions}
    </HeaderContent>
  );
}
