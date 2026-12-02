import { useLayoutEffect, useRef, useState } from "react";
import { ChatHeader } from "./ChatHeader";
import { FleetStrip } from "./FleetStrip";
import { MessagesTimeline } from "./MessagesTimeline";
import { Composer } from "./Composer";
import { FileDropZone } from "./FileDropZone";
import { NewChatEmptyState } from "./NewChatEmptyState";
import { ProjectInfoWidget } from "../layout/ProjectInfoWidget";
import { ElicitationModal } from "./ElicitationModal";
import { runsRespondElicitation } from "../../lib/ipc";
import { useRunsStore } from "../../stores/runs";
import { useUiStore } from "../../stores/ui";
import { useThreadsStore } from "../../stores/threads";

export function ChatColumn({ title, threadId }: { title?: string; threadId?: string }) {
  const projectWidgetOpen = useUiStore((s) => s.projectWidgetOpen);
  const rightPanelOpen = useUiStore((s) => s.rightPanelOpen);
  const isSubagent = useThreadsStore((s) =>
    threadId ? Boolean(s.threads.find((thread) => thread.id === threadId)?.parentThreadId) : false,
  );
  const activeElicitation = useRunsStore((s) => s.activeElicitation);
  const elicitationHere = useRunsStore((s) =>
    Boolean(
      threadId &&
      s.activeElicitation &&
      s.runsByThread[threadId]?.some((run) => run.id === s.activeElicitation?.runId),
    ),
  );
  const overlayRef = useRef<HTMLDivElement>(null);
  const [overlayHeight, setOverlayHeight] = useState(0);
  // The glass composer floats over the transcript; its height grows with the
  // queue, attachments and approvals, so the clear space must follow it.
  useLayoutEffect(() => {
    const el = overlayRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const measure = () => setOverlayHeight(el.getBoundingClientRect().height);
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    measure();
    return () => observer.disconnect();
  }, [threadId]);
  if (!threadId) {
    return (
      <div className="flex min-h-0 min-w-[400px] flex-1 flex-col bg-canvas">
        <ChatHeader title={title} />
        <NewChatEmptyState />
      </div>
    );
  }
  return (
    <FileDropZone className="relative flex min-h-0 min-w-[400px] flex-1 flex-col bg-canvas">
      <ChatHeader title={title} threadId={threadId} />
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div className="relative flex min-h-0 flex-1 flex-col">
          <FleetStrip threadId={threadId} />
          <MessagesTimeline
            threadId={threadId}
            composerOverlay={overlayHeight > 0}
            composerClearance={overlayHeight}
          />
          {projectWidgetOpen && !rightPanelOpen && <ProjectInfoWidget threadId={threadId} />}
        </div>
        <div ref={overlayRef} className="pointer-events-none absolute inset-x-0 bottom-0 z-20">
          {elicitationHere && activeElicitation && (
            <div className="pointer-events-auto">
              <ElicitationModal
                inline
                key={activeElicitation.requestId}
                request={activeElicitation}
                onSubmit={(action, content) => {
                  const { runId, requestId } = activeElicitation;
                  // Keep the form and its values until the answer is accepted;
                  // a failed send must not throw the user's input away.
                  void runsRespondElicitation(runId, requestId, action, content)
                    .then(() => useRunsStore.getState().clearElicitation(requestId))
                    .catch((err) => {
                      console.error("runs_respond_elicitation failed", err);
                      useUiStore.getState().setGlobalError({
                        kind: "protocol",
                        message: err instanceof Error ? err.message : String(err),
                      });
                    });
                }}
              />
            </div>
          )}
          {!isSubagent && <Composer threadId={threadId} />}
        </div>
      </div>
    </FileDropZone>
  );
}
