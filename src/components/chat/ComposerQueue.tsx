import { useState } from "react";
import { CornerUpRight, GripVertical, Pencil, X } from "lucide-react";
import { useT } from "../../lib/i18n";

export const QUEUE_ROW_HEIGHT = 32;

export type DragState = {
  id: string;
  startY: number;
  offset: number;
  index: number;
};

export type ComposerQueueItem = { id: string; text: string };

export function ComposerQueue({
  threadId,
  queue,
  editingQueueId,
  runActive,
  canLiveSteer,
  glassOpacity,
  onMove,
  onSteerOrMove,
  onEdit,
  onRemove,
  onError,
}: {
  threadId: string;
  queue: ComposerQueueItem[];
  editingQueueId: string | null;
  runActive: boolean;
  canLiveSteer: boolean;
  glassOpacity: number;
  onMove: (from: number, to: number) => void;
  onSteerOrMove: (item: ComposerQueueItem, index: number) => void;
  onEdit: (item: ComposerQueueItem) => void;
  onRemove: (item: ComposerQueueItem) => void;
  onError?: (error: unknown) => void;
}) {
  const t = useT();
  const [dragState, setDragState] = useState<DragState | null>(null);

  return (
    <div data-thread-id={threadId} className="relative z-0 mx-auto -mb-3 w-full max-w-3xl px-3">
      <div
        className="flex flex-col overflow-hidden rounded-t-[18px] border border-b-0 border-border-strong pt-1 pb-4 backdrop-blur-(--composer-blur) backdrop-saturate-[1.08]"
        style={{
          backgroundColor: `color-mix(in srgb, var(--composer-tint) ${glassOpacity}%, transparent)`,
          boxShadow: "var(--shadow-composer)",
        }}
      >
        {queue.map((item, index) => {
          const dragging = dragState?.id === item.id;
          // No live run means the head failed to start (auto-dispatch
          // error): the same row is retryable regardless of steering.
          const retryHead = index === 0 && !runActive;
          return (
            <div
              key={item.id}
              onPointerDown={(event) => {
                if (editingQueueId !== null) return;
                const target = event.target as HTMLElement;
                if (
                  !target.closest("[data-drag-handle]") &&
                  target.closest("button, input, select, textarea, a")
                )
                  return;
                event.preventDefault();
                try {
                  event.currentTarget.setPointerCapture?.(event.pointerId);
                } catch (error) {
                  onError?.(error);
                }
                setDragState({ id: item.id, startY: event.clientY, offset: 0, index });
              }}
              onPointerMove={(event) => {
                if (!dragging) return;
                setDragState((current) =>
                  current && current.id === item.id
                    ? { ...current, offset: event.clientY - current.startY }
                    : current,
                );
              }}
              onPointerUp={() => {
                if (!dragging || !dragState) return;
                const to = Math.max(
                  0,
                  Math.min(
                    queue.length - 1,
                    index + Math.round(dragState.offset / QUEUE_ROW_HEIGHT),
                  ),
                );
                onMove(index, to);
                setDragState(null);
              }}
              onPointerCancel={() => setDragState(null)}
              className={`relative flex touch-none items-center gap-2 px-2 py-1.5 select-none transition-transform duration-150 ease-out ${
                dragging
                  ? "z-10 rounded-(--radius-sm) bg-surface-raised/90 shadow-(--shadow-composer)"
                  : ""
              } ${editingQueueId === item.id ? "bg-warning/5" : ""}`}
              style={dragging ? { transform: `translateY(${dragState.offset}px)` } : undefined}
            >
              <button
                type="button"
                data-drag-handle
                aria-label={t("composer.queue.reorderAria")}
                title={t("composer.queue.dragTitle")}
                className="flex h-5 w-4 cursor-grab touch-none items-center justify-center text-text-tertiary active:cursor-grabbing"
              >
                <GripVertical size={13} />
              </button>
              <p className="min-w-0 flex-1 truncate text-sm text-text-secondary">{item.text}</p>
              <button
                type="button"
                aria-label={
                  retryHead
                    ? t("common.retry")
                    : index === 0
                      ? t("composer.queue.steerAria")
                      : t("composer.queue.moveToFront")
                }
                title={
                  index > 0
                    ? t("composer.queue.moveToFront")
                    : retryHead
                      ? t("common.retry")
                      : canLiveSteer
                        ? t("composer.queue.steerTitle")
                        : t("composer.queue.steerQueuedTitle")
                }
                disabled={index === 0 && runActive && !canLiveSteer}
                onClick={() => onSteerOrMove(item, index)}
                className="flex h-6 items-center gap-1 rounded-(--radius-sm) border border-border-subtle px-1.5 text-xs text-text-tertiary transition hover:bg-hover hover:text-text-secondary disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-text-tertiary"
              >
                <CornerUpRight size={11} />{" "}
                {retryHead
                  ? t("common.retry")
                  : index === 0
                    ? t("composer.queue.steerButton")
                    : t("composer.queue.moveToFront")}
              </button>
              <button
                type="button"
                aria-label={t("composer.queue.editAria")}
                onClick={() => onEdit(item)}
                className="flex h-6 items-center gap-1 rounded-(--radius-sm) border border-border-subtle px-1.5 text-xs text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
              >
                <Pencil size={11} /> {t("composer.queue.edit")}
              </button>
              <button
                type="button"
                aria-label={t("composer.queue.removeAria")}
                onClick={() => onRemove(item)}
                className="flex h-6 w-6 shrink-0 items-center justify-center rounded-(--radius-sm) text-text-tertiary transition hover:bg-hover hover:text-text-secondary"
              >
                <X size={12} />
              </button>
            </div>
          );
        })}
      </div>
    </div>
  );
}
