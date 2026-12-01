import { describe, expect, it, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ElicitationModal } from "../src/components/chat/ElicitationModal";
import type { ElicitationRequest } from "../src/components/chat/ElicitationModal";

const { openExternalUrl } = vi.hoisted(() => ({ openExternalUrl: vi.fn() }));

vi.mock("../src/lib/ipc", async (importOriginal) => {
  const actual = (await importOriginal()) as Record<string, unknown>;
  return { ...actual, openExternalUrl };
});

const MESSAGE = "The agent needs input to continue";

function makeRequest(
  detail: Record<string, unknown>,
  message: string = MESSAGE,
): ElicitationRequest {
  return { runId: "run-1", requestId: "req-1", message, detail };
}

describe("ElicitationModal", () => {
  it("form mode: renders message and fields, accepts with collected content", async () => {
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest(
          {
            mode: "form",
            requestedSchema: {
              type: "object",
              title: "Setup",
              properties: {
                name: { type: "string", title: "Project name" },
                color: { type: "string", title: "Color", enum: ["red", "green", "blue"] },
              },
              required: ["name"],
            },
          },
          "Configure the project before running",
        )}
        onSubmit={onSubmit}
      />,
    );

    expect(
      screen.getByRole("dialog", { name: "Configure the project before running" }),
    ).toBeVisible();
    expect(screen.getByText("Configure the project before running")).toBeVisible();

    await userEvent.type(screen.getByLabelText("Project name"), "Ada");
    await userEvent.selectOptions(screen.getByLabelText("Color"), "red");
    await userEvent.click(screen.getByRole("button", { name: "Accept" }));

    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith("accept", { name: "Ada", color: "red" });
  });

  it("form mode: Accept stays disabled while a required field is empty", async () => {
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest({
          mode: "form",
          requestedSchema: {
            type: "object",
            properties: { name: { type: "string", title: "Project name" } },
            required: ["name"],
          },
        })}
        onSubmit={onSubmit}
      />,
    );

    const accept = screen.getByRole("button", { name: "Accept" });
    expect(accept).toBeDisabled();

    await userEvent.click(accept);
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("form mode: number and boolean props are sent as real values", async () => {
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest({
          mode: "form",
          requestedSchema: {
            type: "object",
            properties: {
              count: { type: "integer", title: "Count" },
              flag: { type: "boolean", title: "Flag" },
            },
            required: ["count"],
          },
        })}
        onSubmit={onSubmit}
      />,
    );

    await userEvent.type(screen.getByLabelText("Count"), "42");
    await userEvent.click(screen.getByLabelText("Flag"));
    await userEvent.click(screen.getByRole("button", { name: "Accept" }));

    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith("accept", { count: 42, flag: true });
  });

  it("url mode: opens the link before accepting", async () => {
    openExternalUrl.mockReset().mockResolvedValue(undefined);
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest({ mode: "url", url: "https://example.com/connect" })}
        onSubmit={onSubmit}
      />,
    );

    expect(screen.getByText("https://example.com/connect")).toBeVisible();

    await userEvent.click(screen.getByRole("button", { name: "Open URL" }));
    expect(openExternalUrl).toHaveBeenCalledWith("https://example.com/connect");
    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith("accept");

    expect(screen.getByRole("button", { name: "Decline" })).toBeVisible();
  });

  it("url mode: a failed open shows the error and does not accept", async () => {
    openExternalUrl.mockReset().mockRejectedValue(new Error("no browser"));
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest({ mode: "url", url: "https://example.com/connect" })}
        onSubmit={onSubmit}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Open URL" }));
    expect(openExternalUrl).toHaveBeenCalledOnce();
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent(/no browser/);
  });

  it("unknown mode: shows the hint and Decline reports decline", async () => {
    const onSubmit = vi.fn();
    render(
      <ElicitationModal request={makeRequest({ mode: "carrier-pigeon" })} onSubmit={onSubmit} />,
    );

    expect(screen.getByText("The agent sent an unknown request mode")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Accept" })).toBeNull();

    await userEvent.click(screen.getByRole("button", { name: "Decline" }));
    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith("decline");
  });

  it("traps Tab inside the request, cancels on Escape, and restores focus on close", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    const opener = document.createElement("button");
    opener.textContent = "Open request";
    document.body.appendChild(opener);
    opener.focus();

    const { unmount } = render(
      <ElicitationModal
        request={makeRequest({
          mode: "form",
          requestedSchema: {
            type: "object",
            properties: { name: { type: "string", title: "Project name" } },
            required: ["name"],
          },
        })}
        onSubmit={onSubmit}
      />,
    );

    // Opens on the first answerable control.
    expect(screen.getByLabelText("Project name")).toHaveFocus();

    // Tab wraps from the last action back into the request, never to the page.
    const cancel = screen.getByRole("button", { name: "Cancel" });
    cancel.focus();
    await user.tab();
    expect(screen.getByLabelText("Project name")).toHaveFocus();
    await user.tab({ shift: true });
    expect(cancel).toHaveFocus();

    await user.keyboard("{Escape}");
    expect(onSubmit).toHaveBeenCalledWith("cancel");

    unmount();
    expect(opener).toHaveFocus();
    opener.remove();
  });

  it("inline: keeps composer focus, does not trap Tab, and does not cancel on Escape", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    const composer = document.createElement("textarea");
    document.body.appendChild(composer);
    composer.focus();

    render(
      <ElicitationModal
        inline
        request={makeRequest({
          mode: "form",
          requestedSchema: {
            type: "object",
            properties: { name: { type: "string", title: "Project name" } },
          },
        })}
        onSubmit={onSubmit}
      />,
    );

    // A role region, not a dialog: nothing claims the keyboard.
    expect(screen.getByRole("region", { name: MESSAGE })).toBeVisible();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(composer).toHaveFocus();

    // Tab leaves the inline request instead of wrapping back into it.
    const cancel = screen.getByRole("button", { name: "Cancel" });
    cancel.focus();
    await user.tab();
    expect(cancel).not.toHaveFocus();

    await user.keyboard("{Escape}");
    expect(onSubmit).not.toHaveBeenCalled();

    composer.remove();
  });

  it("question mode: supports single-choice option, custom free-text input, or both", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest(
          {
            mode: "question",
            questions: [
              {
                id: "arch",
                question: "Which storage engine should we use?",
                options: ["SQLite (Recommended)", "PostgreSQL", "In-memory"],
                multiSelect: false,
              },
            ],
          },
          "Which storage engine should we use?",
        )}
        onSubmit={onSubmit}
      />,
    );

    const submit = screen.getByRole("button", { name: "Submit" });
    expect(submit).toBeDisabled();

    // Pick an option AND add custom detail in the free-text input.
    await user.click(screen.getByRole("radio", { name: /SQLite \(Recommended\)/i }));
    expect(submit).not.toBeDisabled();

    const customInput = screen.getByPlaceholderText(/Type your own answer/i);
    await user.type(customInput, "enable WAL mode");
    await user.click(submit);

    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith(
      "accept",
      expect.objectContaining({
        selected: ["SQLite (Recommended)"],
        customText: "enable WAL mode",
        answer: "SQLite (Recommended); enable WAL mode",
      }),
    );
  });

  it("question mode: allows submitting a custom free-text answer without selecting a preset option", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(
      <ElicitationModal
        request={makeRequest(
          {
            mode: "question",
            questions: [
              {
                id: "approach",
                question: "How should we migrate?",
                options: ["Big bang", "Dual write"],
                multiSelect: true,
              },
            ],
          },
          "How should we migrate?",
        )}
        onSubmit={onSubmit}
      />,
    );

    const customInput = screen.getByPlaceholderText(/Type your own answer/i);
    await user.type(customInput, "Shadow reads first{Enter}");

    expect(onSubmit).toHaveBeenCalledOnce();
    expect(onSubmit).toHaveBeenCalledWith(
      "accept",
      expect.objectContaining({
        selected: [],
        customText: "Shadow reads first",
        answer: "Shadow reads first",
      }),
    );
  });
});
