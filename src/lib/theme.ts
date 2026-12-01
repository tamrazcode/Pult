import type { ThemeName } from "../stores/settings";
import type { TranslationKey } from "./i18n";

/** Valid themes, in picker order (§6.6). */
export const THEMES: { id: ThemeName; labelKey: TranslationKey }[] = [
  { id: "dark", labelKey: "settings.appearance.theme.dark" },
  { id: "light", labelKey: "settings.appearance.theme.light" },
  { id: "graphite", labelKey: "settings.appearance.theme.graphite" },
];

/** The app's fixed accent: bright lime (no accent picker). */
export const ACCENT_HUE = 90;

/**
 * Applies the theme and the fixed lime accent to the document: themes swap the
 * token block via `data-theme`; accent/mention/monogram tokens are regenerated
 * from HSL (§6.6).
 */
export function applyTheme(theme: ThemeName): void {
  const root = document.documentElement;
  if (theme === "dark") delete root.dataset.theme;
  else root.dataset.theme = theme;
  // Lime is bright, so the foreground is always the dark canvas ink.
  const accent = `hsl(${ACCENT_HUE} 72% 42%)`;
  const hover = `hsl(${ACCENT_HUE} 72% 36%)`;
  root.style.setProperty("--accent", accent);
  root.style.setProperty("--accent-hover", hover);
  root.style.setProperty("--accent-fg", "#0d0d0f");
  root.style.setProperty("--mention-bg", `color-mix(in oklab, ${accent} 16%, transparent)`);
  root.style.setProperty("--monogram-bg", `color-mix(in oklab, ${accent} 28%, var(--canvas))`);
  root.style.setProperty("--monogram-fg", "#0d0d0f");
}
