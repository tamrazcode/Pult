import type { ProviderBrand } from "../components/chat/ProviderLogo";

/** Providers shown in the Add provider grid, installed or not. */
export interface ProviderCatalogEntry {
  id: string;
  displayName: string;
  /** Translation key rendered with t(). */
  description: string;
  brand: ProviderBrand;
  /** DetectedAgent.suggestedInstanceId, when the CLI is on PATH. */
  detectedId: string;
  command: string;
  args: string[];
  /** No ACP path yet: the row is visible but cannot be added as ACP. */
  adapterRequired?: boolean;
  experimental?: boolean;
  /** npm package Pult can install for one-click connect. */
  installPackage?: string;
  /** Translation key for how to get the CLI when Pult has no installer. */
  manualInstallHint?: string;
  /** Optional env var for API-key auth instead of a subscription login. */
  apiKeyEnv?: string;
  /** Backend driver id; defaults to `acp`. */
  driver?: string;
}

export const PROVIDER_CATALOG: ProviderCatalogEntry[] = [
  {
    id: "codex",
    displayName: "Codex",
    description: "settings.catalog.codex",
    brand: "codex",
    detectedId: "codex",
    command: "npx",
    args: ["-y", "@agentclientprotocol/codex-acp"],
    installPackage: "@openai/codex",
    apiKeyEnv: "OPENAI_API_KEY",
  },
  {
    id: "claude-code",
    displayName: "Claude",
    description: "settings.catalog.claude",
    brand: "claude",
    detectedId: "claude-code",
    command: "npx",
    args: ["-y", "@zed-industries/claude-code-acp"],
    installPackage: "@anthropic-ai/claude-code",
    apiKeyEnv: "ANTHROPIC_API_KEY",
  },
  {
    id: "cursor",
    displayName: "Cursor",
    description: "settings.catalog.cursor",
    brand: "cursor",
    detectedId: "cursor",
    command: "cursor-agent",
    args: ["acp"],
    experimental: true,
    manualInstallHint: "settings.catalog.cursorHint",
  },
  {
    id: "grok",
    displayName: "Grok",
    description: "settings.catalog.grok",
    brand: "grok",
    detectedId: "grok",
    command: "grok",
    args: ["agent", "stdio"],
    manualInstallHint: "settings.catalog.grokHint",
  },
  {
    id: "opencode",
    displayName: "OpenCode",
    description: "settings.catalog.opencode",
    brand: "opencode",
    detectedId: "opencode",
    command: "opencode",
    args: ["acp"],
    installPackage: "opencode-ai",
  },
  {
    id: "gemini-cli",
    displayName: "Gemini",
    description: "settings.catalog.gemini",
    brand: "gemini",
    detectedId: "gemini-cli",
    command: "gemini",
    args: ["--experimental-acp"],
    installPackage: "@google/gemini-cli",
    apiKeyEnv: "GEMINI_API_KEY",
  },
  {
    id: "antigravity",
    displayName: "Antigravity",
    description: "settings.catalog.antigravity",
    brand: "antigravity",
    detectedId: "antigravity",
    command: "agy_acp_server",
    args: [],
    manualInstallHint: "settings.catalog.antigravityHint",
  },
  {
    id: "muse",
    displayName: "Muse Code",
    description: "settings.catalog.muse",
    brand: "muse",
    detectedId: "muse",
    command: "muse",
    args: ["acp"],
    experimental: true,
    apiKeyEnv: "META_API_KEY",
    manualInstallHint: "settings.catalog.museHint",
  },
  {
    id: "pi",
    displayName: "Pi",
    description: "settings.catalog.pi",
    brand: "pi",
    detectedId: "pi",
    command: "pi",
    args: [],
    experimental: true,
    driver: "pi_rpc",
    manualInstallHint: "settings.catalog.piHint",
  },
];
