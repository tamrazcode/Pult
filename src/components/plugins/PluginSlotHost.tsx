import { useEffect, useMemo, useState } from "react";
import {
  pluginsReadEntry,
  type PluginEntryBundle,
  type PluginInfo,
  type PluginRenderOutput,
} from "../../lib/ipc";
import { executeSandboxedPlugin } from "../../lib/pluginSandbox";

const EMPTY_PLUGINS: PluginInfo[] = [];

const defaultLoadBundle = (id: string, entryId: string): Promise<PluginEntryBundle> =>
  pluginsReadEntry(id, "slot", entryId);

const defaultRunSandbox = (bundle: PluginEntryBundle): Promise<PluginRenderOutput> =>
  executeSandboxedPlugin(bundle);

interface SlotOutput {
  key: string;
  output: PluginRenderOutput;
}

interface PluginSlotHostProps {
  /** Surface id matching `PluginSlotDef.mount`, e.g. "chat.header". */
  mount: string;
  plugins?: PluginInfo[];
  loadBundle?: (id: string, entryId: string) => Promise<PluginEntryBundle>;
  runSandbox?: (bundle: PluginEntryBundle) => Promise<PluginRenderOutput>;
}

/**
 * Runs every enabled plugin slot for one mount and renders only sanitized text:
 * badge, text and list items. Output never becomes HTML.
 */
export function PluginSlotHost({
  mount,
  plugins = EMPTY_PLUGINS,
  loadBundle = defaultLoadBundle,
  runSandbox = defaultRunSandbox,
}: PluginSlotHostProps) {
  const [outputs, setOutputs] = useState<SlotOutput[]>([]);

  const entries = useMemo(
    () =>
      plugins
        .filter((plugin) => plugin.enabled === true)
        .flatMap((plugin) =>
          (plugin.slotDefs ?? [])
            .filter((slot) => slot.mount === mount)
            .map((slot) => ({ pluginId: plugin.id, entryId: slot.id })),
        ),
    [plugins, mount],
  );

  useEffect(() => {
    if (entries.length === 0) {
      setOutputs([]);
      return;
    }
    let cancelled = false;
    void Promise.all(
      entries.map(async ({ pluginId, entryId }) => {
        try {
          const bundle = await loadBundle(pluginId, entryId);
          const output = await runSandbox(bundle);
          return { key: `${pluginId}:${entryId}`, output };
        } catch {
          // A broken plugin loses its slot; the host keeps rendering.
          return null;
        }
      }),
    ).then((values) => {
      if (cancelled) return;
      setOutputs(values.filter((value): value is SlotOutput => value !== null));
    });
    return () => {
      cancelled = true;
    };
  }, [entries, loadBundle, runSandbox]);

  if (outputs.length === 0) return null;

  return (
    <div
      data-plugin-slot={mount}
      className="flex min-w-0 shrink items-center gap-2 text-xs text-text-tertiary"
    >
      {outputs.map(({ key, output }) => (
        <div key={key} className="flex min-w-0 items-center gap-1.5">
          {output.badge && (
            <span className="shrink-0 rounded-(--radius-sm) border border-border-subtle px-1.5 py-0.5 font-medium text-text-secondary">
              {output.badge}
            </span>
          )}
          {output.text && <span className="truncate">{output.text}</span>}
          {output.items && output.items.length > 0 && (
            <ul className="flex min-w-0 items-center gap-1.5">
              {output.items.map((item, index) => (
                <li key={index} className="truncate">
                  {item}
                </li>
              ))}
            </ul>
          )}
        </div>
      ))}
    </div>
  );
}
