import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";

vi.mock("@tanstack/react-router", () => ({
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: "/chat" } }),
  useRouter: () => ({ navigate: vi.fn(async () => undefined) }),
}));

import { PlanCard } from "../src/components/chat/PlanCard";
import { ApprovalCard, keyHint } from "../src/components/chat/ApprovalCard";
import { ActionGroupRow } from "../src/components/chat/ActionGroupRow";
import { FinishDivider, formatElapsed } from "../src/components/chat/TurnFooter";
import { ComposerQueue } from "../src/components/chat/ComposerQueue";
import { ComposerMentionMenu } from "../src/components/chat/ComposerMentionMenu";
import { ComposerSlashMenu } from "../src/components/chat/ComposerSlashMenu";
import {
  MessagesTimeline,
  ThinkingAscii,
  computeUserClampHeight,
  formatElapsed as formatElapsedReexport,
} from "../src/components/chat/MessagesTimeline";
import {
  Composer,
  extractMentionQuery,
  formatSlashInsertion,
  shouldCancelOnEscape,
} from "../src/components/chat/Composer";

describe("P2-4 module decomposition contracts", () => {
  it("preserves re-exports from MessagesTimeline and Composer", () => {
    expect(typeof MessagesTimeline).toBe("function");
    expect(typeof ThinkingAscii).toBe("function");
    expect(typeof computeUserClampHeight).toBe("function");
    expect(formatElapsedReexport).toBe(formatElapsed);

    expect(typeof Composer).toBe("function");
    expect(typeof formatSlashInsertion).toBe("function");
    expect(typeof shouldCancelOnEscape).toBe("function");
    expect(typeof extractMentionQuery).toBe("function");
  });

  it("renders PlanCard entries cleanly", () => {
    render(
      <PlanCard
        entries={[
          { content: "Inspect runtime", status: "completed" },
          { content: "Split modules", status: "in_progress" },
        ]}
      />,
    );
    expect(screen.getByText("Inspect runtime")).toBeTruthy();
    expect(screen.getByText("Split modules")).toBeTruthy();
  });

  it("renders ApprovalCard options with keyboard hints", () => {
    expect(keyHint("allow_once")).toBe("A");
    expect(keyHint("allow_always")).toBe("S");
    expect(keyHint("reject_once")).toBe("D");

    render(
      <ApprovalCard
        runId="run-1"
        approval={{
          requestId: "req-1",
          title: "Run cargo test",
          options: [
            { optionId: "opt-a", name: "Allow once", kind: "allow_once" },
            { optionId: "opt-r", name: "Reject", kind: "reject_once" },
          ],
        }}
      />,
    );
    expect(screen.getByText("Run cargo test")).toBeTruthy();
    expect(screen.getByText("A")).toBeTruthy();
    expect(screen.getByText("D")).toBeTruthy();
  });

  it("renders ActionGroupRow and expands details on click", () => {
    render(
      <ActionGroupRow
        threadId="th-1"
        entries={[
          {
            key: "tool-1",
            item: {
              type: "tool",
              toolCallId: "tc-1",
              title: "Read src/lib.rs",
              kind: "read",
              status: "completed",
              locations: [],
            },
          },
        ]}
      />,
    );
    const btn = screen.getByRole("button");
    expect(btn.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(btn);
    expect(btn.getAttribute("aria-expanded")).toBe("true");
  });

  it("renders FinishDivider and TurnFooter helpers", () => {
    expect(formatElapsed(1000, 66000)).toBe("1m 5s");
    render(<FinishDivider stopReason="end_turn" />);
    expect(document.body.textContent).toBeTruthy();
  });

  it("renders ComposerQueue, ComposerMentionMenu, and ComposerSlashMenu", () => {
    const onPickMention = vi.fn();
    const onPickSlash = vi.fn();
    const onEdit = vi.fn();
    const onRemove = vi.fn();
    const onSteerOrMove = vi.fn();
    const onMove = vi.fn();

    render(
      <div>
        <ComposerQueue
          threadId="th-1"
          queue={[{ id: "q1", text: "Follow up task" }]}
          editingQueueId={null}
          runActive={true}
          canLiveSteer={true}
          glassOpacity={85}
          onMove={onMove}
          onSteerOrMove={onSteerOrMove}
          onEdit={onEdit}
          onRemove={onRemove}
        />
        <ComposerMentionMenu
          files={["src/main.rs"]}
          activeIndex={0}
          onSelectIndex={vi.fn()}
          onPick={onPickMention}
        />
        <ComposerSlashMenu
          commands={[{ name: "compact", description: "Compact context" }]}
          activeIndex={0}
          onSelectIndex={vi.fn()}
          onPick={onPickSlash}
        />
      </div>,
    );

    expect(screen.getByText("Follow up task")).toBeTruthy();
    fireEvent.click(screen.getByText("src/main.rs"));
    expect(onPickMention).toHaveBeenCalledWith("src/main.rs");
    fireEvent.click(screen.getByText("/compact"));
    expect(onPickSlash).toHaveBeenCalledWith({ name: "compact", description: "Compact context" });
  });
});
