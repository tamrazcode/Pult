import { useT } from "../../lib/i18n";

/**
 * The `@token` being typed at the caret, for file mentions. A token must start
 * after whitespace/bracket, so `foo@bar.com` never opens the menu.
 */
export function extractMentionQuery(
  text: string,
  caret: number,
): { start: number; query: string } | null {
  const before = text.slice(0, caret);
  const match = /(^|[\s([{])@([^\s@]*)$/.exec(before);
  if (!match) return null;
  return { start: caret - match[2].length - 1, query: match[2] };
}

export function ComposerMentionMenu({
  files,
  activeIndex,
  onSelectIndex,
  onPick,
}: {
  files: string[];
  activeIndex: number;
  onSelectIndex: (index: number) => void;
  onPick: (path: string) => void;
}) {
  const t = useT();

  return (
    <div
      className="absolute bottom-full left-0 mb-2 max-h-56 w-full overflow-y-auto rounded-(--radius-md) border border-border-strong bg-surface-raised py-1 shadow-(--shadow-composer)"
      role="listbox"
      aria-label={t("composer.workspaceFiles")}
    >
      <p className="px-3 py-1 text-xs tracking-wider text-text-tertiary uppercase">
        {t("composer.mention.files")}
      </p>
      {files.map((path, i) => (
        <button
          key={path}
          role="option"
          aria-selected={i === activeIndex}
          onClick={() => onPick(path)}
          onMouseEnter={() => onSelectIndex(i)}
          className={`flex w-full items-center px-3 py-1 text-left font-mono text-xs ${
            i === activeIndex ? "bg-hover text-text-primary" : "text-text-secondary"
          }`}
        >
          <span className="truncate">{path}</span>
        </button>
      ))}
    </div>
  );
}
