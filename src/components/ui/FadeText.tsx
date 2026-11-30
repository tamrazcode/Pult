/**
 * One-line text that ellipsizes when narrow. The full text stays in the DOM for
 * accessibility and selection.
 */
export function FadeText({ text, className }: { text: string; className?: string }) {
  return <span className={`block min-w-0 truncate ${className ?? ""}`}>{text}</span>;
}
