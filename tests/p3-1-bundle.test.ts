import { describe, expect, it } from "vitest";
import { build } from "vite";
import path from "node:path";

type RollupOutputChunk = {
  type: "chunk";
  fileName: string;
  isEntry: boolean;
  code: string;
  facadeModuleId?: string | null;
  moduleIds?: string[];
};

type RollupOutputAsset = {
  type: "asset";
  fileName: string;
  source: string | Uint8Array;
};

describe("P3-1 bundle size optimizations", () => {
  it("excludes xterm from entry chunk, strips non-woff2 KaTeX fonts, and compresses new-thread-bg", async () => {
    const warnings: string[] = [];
    const result = await build({
      configFile: path.resolve(process.cwd(), "vite.config.ts"),
      logLevel: "silent",
      build: {
        write: false,
        rolldownOptions: {
          onwarn(warning, handler) {
            warnings.push(warning.code ?? warning.message);
            handler(warning);
          },
        },
      },
    });

    const outputs = (Array.isArray(result) ? result : [result]).flatMap((item) =>
      "output" in item ? item.output : [],
    ) as Array<RollupOutputChunk | RollupOutputAsset>;

    const chunks = outputs.filter((o): o is RollupOutputChunk => o.type === "chunk");
    const assets = outputs.filter((o): o is RollupOutputAsset => o.type === "asset");

    const entryChunk = chunks.find((c) => c.isEntry);
    expect(entryChunk).toBeDefined();
    expect(entryChunk?.moduleIds?.some((id) => id.includes("@xterm")) ?? false).toBe(false);

    const terminalChunk = chunks.find((c) =>
      c.moduleIds?.some((id) => id.includes("TerminalPanel") || id.includes("@xterm")),
    );
    expect(terminalChunk).toBeDefined();
    expect(terminalChunk?.isEntry).toBe(false);

    const katexAssets = assets.filter((a) => /katex/i.test(a.fileName));
    expect(katexAssets.some((a) => a.fileName.endsWith(".woff2"))).toBe(true);
    expect(
      katexAssets.filter((a) => a.fileName.endsWith(".woff") || a.fileName.endsWith(".ttf")),
    ).toHaveLength(0);

    const bgAssets = assets.filter((a) => /new-thread-bg/i.test(a.fileName));
    expect(bgAssets).toHaveLength(1);
    const bg = bgAssets[0]!;
    expect(bg.fileName).toMatch(/\.(webp|avif)$/i);
    const bgBytes =
      typeof bg.source === "string" ? Buffer.byteLength(bg.source) : bg.source.byteLength;
    expect(bgBytes).toBeLessThanOrEqual(200 * 1024);

    expect(warnings.filter((w) => w === "INEFFECTIVE_DYNAMIC_IMPORT")).toHaveLength(0);
  }, 60_000);
});
