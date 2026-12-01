import {
  appNotify,
  pluginsReadEntry,
  type PluginAction,
  type PluginCommandDef,
  type PluginEntryBundle,
  type PluginEntryKind,
  type PluginInfo,
  type PluginRenderOutput,
} from "./ipc";
import { useDraftsStore } from "../stores/drafts";
import { useThreadsStore } from "../stores/threads";

/**
 * Strict policy for plugin documents: no network, no frames, no fonts, no
 * images. Only the inline bootstrap and plugin script run inside a sandboxed
 * null-origin iframe.
 */
export const PLUGIN_SANDBOX_CSP =
  "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline';";

const MAX_BADGE = 40;
const MAX_TEXT = 2000;
const MAX_ITEMS = 12;
const MAX_ITEM = 200;
const MAX_ACTIONS = 8;
const MAX_ACTION_TEXT = 500;

const OUTPUT_KEYS = new Set(["badge", "text", "items", "actions"]);

/** Caps a value to a plain string; anything else is an invalid output. */
function safeText(value: unknown, max: number, label: string): string {
  if (typeof value !== "string") {
    throw new Error(`Unsupported plugin output: ${label}`);
  }
  return value.slice(0, max);
}

function validateAction(raw: unknown): PluginAction {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new Error("Unsupported or unsafe plugin action");
  }
  const record = raw as Record<string, unknown>;
  if (record.type === "notify") {
    for (const key of Object.keys(record)) {
      if (key !== "type" && key !== "text" && key !== "message") {
        throw new Error("Unsupported or unsafe plugin action");
      }
    }
    if (record.text === undefined && record.message === undefined) {
      throw new Error("Unsupported or unsafe plugin action");
    }
    const text =
      record.text !== undefined ? safeText(record.text, MAX_ACTION_TEXT, "action text") : undefined;
    const message =
      record.message !== undefined
        ? safeText(record.message, MAX_ACTION_TEXT, "action message")
        : undefined;
    return {
      type: "notify",
      ...(text !== undefined ? { text } : {}),
      ...(message !== undefined ? { message } : {}),
    };
  }
  if (record.type === "insertDraft") {
    for (const key of Object.keys(record)) {
      if (key !== "type" && key !== "text") {
        throw new Error("Unsupported or unsafe plugin action");
      }
    }
    return {
      type: "insertDraft",
      text: safeText(record.text, MAX_ACTION_TEXT, "action text"),
    };
  }
  throw new Error("Unsupported or unsafe plugin action");
}

/**
 * Accepts only plain fields the host renders as text. Unknown fields and any
 * action beyond notify/insertDraft are rejected, never coerced.
 */
export function validatePluginRenderOutput(raw: unknown): PluginRenderOutput {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new Error("Unsupported plugin output");
  }
  const record = raw as Record<string, unknown>;
  for (const key of Object.keys(record)) {
    if (!OUTPUT_KEYS.has(key)) {
      throw new Error(`Unsupported plugin output: ${key}`);
    }
  }
  const output: PluginRenderOutput = {};
  if (record.badge !== undefined) output.badge = safeText(record.badge, MAX_BADGE, "badge");
  if (record.text !== undefined) output.text = safeText(record.text, MAX_TEXT, "text");
  if (record.items !== undefined) {
    if (!Array.isArray(record.items)) throw new Error("Unsupported plugin output: items");
    output.items = record.items.slice(0, MAX_ITEMS).map((item) => safeText(item, MAX_ITEM, "item"));
  }
  if (record.actions !== undefined) {
    if (!Array.isArray(record.actions)) throw new Error("Unsupported plugin output: actions");
    output.actions = record.actions.slice(0, MAX_ACTIONS).map(validateAction);
  }
  return output;
}

/** JSON literal that cannot terminate the surrounding <script> element. */
function jsonForScript(value: unknown): string {
  return (JSON.stringify(value) ?? "null")
    .replace(/</g, "\\u003c")
    .replace(/\u2028/g, "\\u2028")
    .replace(/\u2029/g, "\\u2029");
}

// shortcut: entries must be self-contained `export default` code (CSP blocks imports); add a
// bundle loader when plugins need their own dependencies.
/** Turns the documented `export default ...` entry into a function body. */
function entryBody(script: string): string {
  const match = /\bexport\s+default\s+/.exec(script);
  if (!match) return `return (${script});`;
  const start = match.index;
  return `${script.slice(0, start)}return ${script.slice(start + match[0].length)}`;
}

function sandboxHtml(
  nonce: string,
  kind: PluginEntryKind,
  script: string,
  args: Record<string, unknown>,
): string {
  const bootstrap = `
(function () {
  "use strict";
  var nonce = ${jsonForScript(nonce)};
  var kind = ${jsonForScript(kind)};
  var args = ${jsonForScript(args)};
  var entrySource = ${jsonForScript(entryBody(script))};
  var reply = function (payload) {
    try {
      window.parent.postMessage(
        { nonce: nonce, ok: payload.ok, output: payload.output, error: payload.error },
        "*"
      );
    } catch (err) {}
  };
  var fail = function (err) {
    reply({ ok: false, error: String((err && err.message) || err || "Plugin failed") });
  };
  window.addEventListener("error", function (event) { fail(event.error || event.message); });
  window.addEventListener("unhandledrejection", function (event) { fail(event.reason); });
  try {
    var boot = document.createElement("script");
    boot.textContent = "window.__pultEntry = (function () {\\n" + entrySource + "\\n})();";
    document.documentElement.appendChild(boot);
    boot.remove();
    var entry = window.__pultEntry;
    delete window.__pultEntry;
    if (typeof entry !== "function") {
      throw new Error("Plugin entry must export a default function");
    }
    Promise.resolve(entry({ kind: kind, args: args })).then(function (output) {
      reply({ ok: true, output: output });
    }, fail);
  } catch (err) {
    fail(err);
  }
})();
`.trim();

  return `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="${PLUGIN_SANDBOX_CSP}">
<title>Pult plugin</title>
</head>
<body>
<script>
${bootstrap}
</script>
</body>
</html>`;
}

/**
 * Builds the sandbox document for one entry. `args` are empty here; the
 * runtime supplies them to the internal builder with the same policy.
 */
export function buildPluginSandboxHtml(
  nonce: string,
  kind: PluginEntryKind,
  script: string,
): string {
  return sandboxHtml(nonce, kind, script, {});
}

export type PluginSandboxTransport = (
  html: string,
  nonce: string,
  onMessage: (msg: { nonce?: string; ok?: boolean; output?: unknown; error?: string }) => void,
) => { dispose: () => void };

/** Hidden sandboxed iframe; null origin, scripts only, never same-origin. */
const iframeSandboxTransport: PluginSandboxTransport = (html, nonce, onMessage) => {
  const iframe = document.createElement("iframe");
  iframe.setAttribute("sandbox", "allow-scripts");
  iframe.setAttribute("aria-hidden", "true");
  iframe.tabIndex = -1;
  iframe.style.display = "none";
  iframe.srcdoc = html;

  const onWindowMessage = (event: MessageEvent) => {
    if (event.source !== iframe.contentWindow) return;
    const data = event.data as { nonce?: string } | null;
    if (!data || data.nonce !== nonce) return;
    onMessage(data);
  };

  window.addEventListener("message", onWindowMessage);
  document.body.appendChild(iframe);

  return {
    dispose: () => {
      window.removeEventListener("message", onWindowMessage);
      iframe.remove();
    },
  };
};

function createNonce(): string {
  const random = globalThis.crypto?.randomUUID?.();
  return random ?? `pult-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/**
 * Runs one entry in the sandbox and resolves with validated output. A watchdog
 * tears the iframe down so a hanging plugin cannot stall the host.
 */
export function executeSandboxedPlugin(
  bundle: PluginEntryBundle,
  args: Record<string, unknown> = {},
  transport: PluginSandboxTransport = iframeSandboxTransport,
): Promise<PluginRenderOutput> {
  const nonce = createNonce();
  const html = sandboxHtml(nonce, bundle.kind, bundle.script, args);
  const timeoutMs = Math.max(1, bundle.timeoutMs ?? 1500);
  let handle: { dispose: () => void } | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const execution = new Promise<PluginRenderOutput>((resolve, reject) => {
    timer = setTimeout(() => reject(new Error("Plugin execution timed out")), timeoutMs);
    handle = transport(html, nonce, (message) => {
      if (message.nonce !== nonce) return;
      if (message.ok !== true) {
        reject(new Error(message.error || "Plugin execution failed"));
        return;
      }
      try {
        resolve(validatePluginRenderOutput(message.output));
      } catch (err) {
        reject(err);
      }
    });
  });

  return execution.finally(() => {
    if (timer !== undefined) clearTimeout(timer);
    try {
      handle?.dispose();
    } catch {
      // Teardown must not mask the execution result.
    }
  });
}

/**
 * Applies only host actions the sandbox allow-lists: an OS notification and a
 * draft insert on the active thread. No shell, filesystem or navigation.
 */
export function runPluginOutputActions(pluginName: string, actions: PluginAction[]): void {
  const threadId = useThreadsStore.getState().activeThreadId;
  for (const action of actions) {
    if (action.type === "notify") {
      const body = action.text ?? action.message ?? "";
      void appNotify(pluginName, body).catch(() => {
        // OS notifications can be disabled at the system level.
      });
    } else if (action.type === "insertDraft" && threadId) {
      const drafts = useDraftsStore.getState();
      const current = drafts.byThread[threadId] ?? "";
      drafts.setDraft(threadId, current ? `${current}\n${action.text}` : action.text);
    }
  }
}

/** Reads, executes in the sandbox, and applies allow-listed actions for one plugin command. */
export async function executePluginCommand(
  plugin: PluginInfo,
  command: PluginCommandDef,
  args: Record<string, unknown> = {},
): Promise<PluginRenderOutput> {
  const bundle = await pluginsReadEntry(plugin.id, "command", command.id);
  const output = await executeSandboxedPlugin(bundle, args);
  runPluginOutputActions(plugin.name, output.actions ?? []);
  return output;
}
