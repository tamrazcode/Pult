import { createFileRoute } from "@tanstack/react-router";
import { Check } from "lucide-react";
import { useSettingsStore } from "../stores/settings";
import { ACCENT_STOPS, THEMES } from "../lib/theme";
import { useT } from "../lib/i18n";

export const Route = createFileRoute("/settings/appearance")({ component: AppearanceSettings });

/** Theme cards + accent hue picker (§6.6). Every choice applies live. */
function AppearanceSettings() {
  const t = useT();
  const theme = useSettingsStore((s) => s.theme);
  const accentHue = useSettingsStore((s) => s.accentHue);
  const setTheme = useSettingsStore((s) => s.setTheme);
  const setAccentHue = useSettingsStore((s) => s.setAccentHue);
  const glassOpacity = useSettingsStore((s) => s.glassOpacity);
  const setGlassOpacity = useSettingsStore((s) => s.setGlassOpacity);
  const timeFormat = useSettingsStore((s) => s.timeFormat);
  const setTimeFormat = useSettingsStore((s) => s.setTimeFormat);

  return (
    <div className="mx-auto max-w-2xl">
      <h2 className="text-lg font-medium text-text-primary">{t("settings.appearance.title")}</h2>
      <p className="mt-1 text-sm text-text-tertiary">{t("settings.appearance.subtitle")}</p>

      <h2 className="mt-6 text-xs font-semibold tracking-wider text-text-tertiary uppercase">
        {t("settings.appearance.theme")}
      </h2>
      <div
        className="mt-2 grid grid-cols-2 gap-2 sm:grid-cols-4"
        role="radiogroup"
        aria-label={t("settings.appearance.theme")}
      >
        {THEMES.map(({ id, labelKey }) => (
          <button
            key={id}
            role="radio"
            aria-checked={theme === id}
            onClick={() => setTheme(id)}
            className={`rounded-(--radius-md) border p-3 text-left transition ${
              theme === id
                ? "border-accent bg-surface"
                : "border-border-subtle hover:border-border-strong hover:bg-hover"
            }`}
          >
            {/* miniature app window rendered with this theme's own tokens */}
            <span
              data-theme={id}
              aria-hidden
              className="block h-16 overflow-hidden rounded-(--radius-sm) border border-border-subtle bg-canvas"
            >
              <span className="flex h-full bg-panel p-1">
                <span className="flex w-8 flex-col gap-1 p-0.5 pr-1">
                  <span className="h-1.5 w-5 rounded-full bg-text-secondary/80" />
                  <span className="h-1 w-6 rounded-full bg-text-tertiary/50" />
                  <span className="mt-auto flex items-center gap-1">
                    <span className="h-2 w-2 rounded-full bg-accent" />
                    <span className="h-1 w-3 rounded-full bg-text-tertiary/40" />
                  </span>
                </span>
                <span className="flex min-w-0 flex-1 flex-col overflow-clip rounded-[4px] border border-border-subtle bg-canvas">
                  <span className="flex h-3 items-center gap-1 bg-chrome/60 px-1.5">
                    <span className="h-1 w-6 rounded-full bg-text-tertiary/60" />
                    <span className="ml-auto h-1 w-3 rounded-full bg-text-tertiary/40" />
                  </span>
                  <span className="flex flex-1 flex-col gap-1 p-1">
                    <span className="flex items-center gap-1 rounded-[3px] border border-border-subtle bg-surface p-0.5 px-1">
                      <span className="h-1 w-1/2 rounded-full bg-text-primary/80" />
                      <span className="ml-auto h-1 w-2 rounded-sm bg-surface-raised" />
                    </span>
                    <span className="mt-auto flex items-center gap-1 rounded-[3px] border border-border-subtle bg-surface px-1 py-0.5">
                      <span className="h-1.5 flex-1 rounded-sm bg-surface-raised" />
                      <span className="h-1.5 w-3 rounded-full bg-accent" />
                    </span>
                  </span>
                </span>
              </span>
            </span>
            <span className="mt-2 flex items-center gap-1.5 text-sm text-text-primary">
              {t(labelKey)}
              {id === "graphite" && (
                <span className="text-xs font-normal text-text-tertiary">
                  {t("settings.appearance.mainTheme")}
                </span>
              )}
              {theme === id && <Check size={13} className="ml-auto shrink-0 text-accent" />}
            </span>
          </button>
        ))}
      </div>

      <h2 className="mt-6 text-xs font-semibold tracking-wider text-text-tertiary uppercase">
        {t("settings.appearance.accentHeading")}
      </h2>
      <div
        className="mt-2 flex flex-wrap gap-2"
        role="radiogroup"
        aria-label={t("settings.appearance.accentColor")}
      >
        {ACCENT_STOPS.map(({ labelKey, hue }) => (
          <button
            key={t(labelKey)}
            role="radio"
            aria-checked={accentHue === hue}
            title={t(labelKey)}
            onClick={() => setAccentHue(hue)}
            className={`flex h-8 w-8 items-center justify-center rounded-full border-2 transition ${
              accentHue === hue
                ? "border-text-primary"
                : "border-transparent hover:border-border-strong"
            }`}
            style={{
              background:
                hue === null
                  ? "var(--accent)"
                  : `hsl(${hue} 72% ${hue >= 40 && hue <= 100 ? 42 : 57}%)`,
            }}
          >
            {accentHue === hue && (
              <Check size={13} style={{ color: "var(--accent-fg)" }} aria-hidden />
            )}
            {accentHue !== hue && <span className="sr-only">{t(labelKey)}</span>}
          </button>
        ))}
      </div>
      <p className="mt-2 text-xs text-text-tertiary">{t("settings.appearance.stockBlueHint")}</p>

      <h2 className="mt-6 text-xs font-semibold tracking-wider text-text-tertiary uppercase">
        {t("settings.appearance.glassHeading")}
      </h2>
      <label className="mt-2 block">
        <span className="flex items-center justify-between text-sm text-text-primary">
          <span>{t("settings.appearance.composerOpacity")}</span>
          <span className="tnum text-text-tertiary">{glassOpacity}%</span>
        </span>
        <input
          type="range"
          min={0}
          max={100}
          step={1}
          value={glassOpacity}
          onChange={(event) => setGlassOpacity(Number(event.target.value))}
          aria-label={t("settings.appearance.glass")}
          className="mt-2 w-full accent-(--accent)"
        />
      </label>
      <p className="mt-2 text-xs text-text-tertiary">{t("settings.appearance.glassHint")}</p>

      <h2 className="mt-6 text-xs font-semibold tracking-wider text-text-tertiary uppercase">
        {t("settings.appearance.timeHeading")}
      </h2>
      <label className="mt-2 block">
        <span className="text-sm text-text-primary">{t("settings.appearance.timeFormat")}</span>
        <select
          value={timeFormat}
          onChange={(event) => setTimeFormat(event.target.value === "12h" ? "12h" : "24h")}
          className="mt-2 w-full rounded-(--radius-sm) border border-border-subtle bg-surface px-2 py-1.5 text-sm text-text-primary"
        >
          <option value="24h">{t("settings.appearance.timeFormat24")}</option>
          <option value="12h">{t("settings.appearance.timeFormat12")}</option>
        </select>
      </label>
      <p className="mt-2 text-xs text-text-tertiary">{t("settings.appearance.timeHint")}</p>
    </div>
  );
}
