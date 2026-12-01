import { useEffect, useRef } from "react";
import { activityValue } from "../../lib/asciiWave";

const CELL_W = 11;
const CELL_H = 15;
const ACTIVE_FPS = 24;
const IDLE_FPS = 8;

function glyphFor(brightness: number, col: number, row: number): string {
  const noise = Math.sin(col * 12.9898 + row * 78.233) * 43758.5453;
  const pick = Math.abs(noise - Math.floor(noise));
  if (brightness > 0.7) return pick > 0.5 ? "#" : "*";
  if (brightness > 0.5) return pick > 0.5 ? "+" : "*";
  if (brightness > 0.32) return pick > 0.4 ? "·" : ":";
  return pick > 0.6 ? "." : " ";
}

/**
 * Living ASCII field behind the composer: it reacts to the agent's current
 * tool kind, and the translucent composer blurs it like frosted glass.
 */
export function ComposerActivity({ kind, active }: { kind: string; active: boolean }) {
  const wrapRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const kindRef = useRef(kind);
  const activeRef = useRef(active);
  kindRef.current = kind;
  activeRef.current = active;

  useEffect(() => {
    const canvas = canvasRef.current;
    const wrap = wrapRef.current;
    if (!canvas || !wrap) return;
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    let width = 1;
    let height = 1;
    let cols = 0;
    let rows = 0;
    let accent = "hsl(90 72% 42%)";
    let muted = "#818181";
    let frame = 0;
    let last = 0;
    let stopped = false;

    const readColors = () => {
      const styles = getComputedStyle(document.documentElement);
      accent = styles.getPropertyValue("--accent").trim() || accent;
      muted = styles.getPropertyValue("--text-tertiary").trim() || muted;
    };

    const resize = () => {
      const rect = wrap.getBoundingClientRect();
      width = Math.max(1, Math.floor(rect.width));
      height = Math.max(1, Math.floor(rect.height));
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      canvas.width = Math.floor(width * dpr);
      canvas.height = Math.floor(height * dpr);
      canvas.style.width = `${width}px`;
      canvas.style.height = `${height}px`;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      cols = Math.ceil(width / CELL_W);
      rows = Math.ceil(height / CELL_H);
      readColors();
    };

    const draw = (now: number) => {
      ctx.clearRect(0, 0, width, height);
      ctx.font = `11px "JetBrains Mono", ui-monospace, monospace`;
      ctx.textBaseline = "top";
      const running = activeRef.current;
      ctx.fillStyle = running ? accent : muted;
      for (let row = 0; row < rows; row += 1) {
        for (let col = 0; col < cols; col += 1) {
          const x = col * CELL_W + CELL_W / 2;
          const y = row * CELL_H;
          const brightness = activityValue(x, y, width, now, kindRef.current, running);
          const glyph = glyphFor(brightness, col, row);
          if (glyph === " ") continue;
          ctx.globalAlpha = Math.min(0.8, 0.08 + brightness * 0.9);
          ctx.fillText(glyph, x - CELL_W / 2, y);
        }
      }
      ctx.globalAlpha = 1;
    };

    const loop = (now: number) => {
      if (stopped) return;
      frame = requestAnimationFrame(loop);
      const fps = activeRef.current ? ACTIVE_FPS : IDLE_FPS;
      if (now - last < 1000 / fps) return;
      last = now;
      draw(now);
    };

    const onVisibility = () => {
      if (document.hidden) cancelAnimationFrame(frame);
      else {
        last = 0;
        frame = requestAnimationFrame(loop);
      }
    };

    resize();
    const observer = new ResizeObserver(() => {
      resize();
      if (reduced) draw(performance.now());
    });
    observer.observe(wrap);
    const themeObserver = new MutationObserver(() => {
      readColors();
      if (reduced) draw(performance.now());
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });

    if (reduced) {
      draw(performance.now());
    } else {
      frame = requestAnimationFrame(loop);
      document.addEventListener("visibilitychange", onVisibility);
    }

    return () => {
      stopped = true;
      cancelAnimationFrame(frame);
      observer.disconnect();
      themeObserver.disconnect();
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);

  return (
    <div
      ref={wrapRef}
      aria-hidden
      data-composer-ambient
      data-ambient-state={active ? "working" : "idle"}
      data-ambient-kind={kind}
      className="pointer-events-none absolute inset-x-0 bottom-0 z-0 h-44 overflow-hidden"
    >
      <canvas ref={canvasRef} className="h-full w-full" />
    </div>
  );
}
