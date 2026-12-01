import { useT } from "../../lib/i18n";
import type { CommandInfo } from "../../lib/types";

/** What a picked slash command inserts: the leading "/" is part of the command. */
export function formatSlashInsertion(command: CommandInfo): string {
  return `/${command.name} `;
}

export function ComposerSlashMenu({
  commands,
  activeIndex,
  onSelectIndex,
  onPick,
}: {
  commands: CommandInfo[];
  activeIndex: number;
  onSelectIndex: (index: number) => void;
  onPick: (command: CommandInfo) => void;
}) {
  const t = useT();

  return (
    <div
      className="absolute bottom-full left-0 mb-2 w-full overflow-hidden rounded-(--radius-md) border border-border-strong bg-surface-raised shadow-(--shadow-composer)"
      role="listbox"
      aria-label={t("composer.agentCommands")}
    >
      {commands.map((command, i) => (
        <button
          key={command.name}
          role="option"
          aria-selected={i === activeIndex}
          onClick={() => onPick(command)}
          onMouseEnter={() => onSelectIndex(i)}
          className={`flex w-full items-baseline gap-2 px-3 py-1.5 text-left ${
            i === activeIndex ? "bg-hover" : ""
          }`}
        >
          <span className="font-mono text-sm text-accent">/{command.name}</span>
          <span className="truncate text-xs text-text-tertiary">{command.description}</span>
        </button>
      ))}
    </div>
  );
}
