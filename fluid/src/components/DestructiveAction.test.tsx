/**
 * The two-step confirm itself, rendered on its own: it reaches no API and
 * needs no screen around it, so it is tested directly rather than through a
 * card that happens to use it.
 *
 * What is pinned here is the third step the domain page asked for - a
 * confirmation that will not fire until the name of the thing being destroyed
 * has been typed exactly - and the two ways of owning the confirmation, the
 * control's own and a parent's.
 */

import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { repeatEnter } from "../test/heldEnter";
import { DestructiveAction } from "./DestructiveAction";

describe("the destructive action", () => {
  it("keeps the confirm press inert until the exact name is typed", async () => {
    const onConfirm = vi.fn();
    render(
      <DestructiveAction
        label="Unregister domain"
        confirmLabel="Confirm unregister"
        pending={false}
        requireMatch="eng"
        onConfirm={onConfirm}
      />,
    );

    await userEvent.click(
      screen.getByRole("button", { name: "Unregister domain" }),
    );
    const confirm = screen.getByRole("button", { name: "Confirm unregister" });
    // Armed and refusing: the field is empty, so the press says so and does
    // nothing when it is pressed anyway.
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(confirm);
    expect(onConfirm).not.toHaveBeenCalled();

    const field = screen.getByLabelText("Type eng to confirm");
    await userEvent.type(field, "en");
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(confirm);
    expect(onConfirm).not.toHaveBeenCalled();

    await userEvent.type(field, "g");
    expect(confirm).toHaveAttribute("aria-disabled", "false");
    await userEvent.click(confirm);
    expect(onConfirm).toHaveBeenCalledWith("eng");
  });

  it("is not confirmed by the held key that asked", async () => {
    const onConfirm = vi.fn();
    render(
      <DestructiveAction
        label="Remove"
        confirmLabel="Confirm remove"
        pending={false}
        onConfirm={onConfirm}
      />,
    );
    screen.getByRole("button", { name: "Remove" }).focus();
    await userEvent.keyboard("{Enter}");
    const confirm = screen.getByRole("button", { name: "Confirm remove" });
    expect(confirm).toHaveFocus();
    expect(repeatEnter()).toBe(false);
    expect(onConfirm).not.toHaveBeenCalled();

    // A new press is an answer. Held on, it does not ask again.
    await userEvent.keyboard("{Enter}");
    expect(onConfirm).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Remove" })).toHaveFocus();
    expect(repeatEnter()).toBe(false);
  });

  it("leaves a held Enter to a text field in the question", async () => {
    render(
      <DestructiveAction
        label="Remove"
        confirmLabel="Confirm remove"
        pending={false}
        onConfirm={vi.fn()}
      >
        {() => <textarea aria-label="Why" />}
      </DestructiveAction>,
    );
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    screen.getByLabelText("Why").focus();
    expect(repeatEnter()).toBe(true);
  });

  it("treats a near miss as a miss, case and all", async () => {
    const onConfirm = vi.fn();
    render(
      <DestructiveAction
        label="Make private"
        confirmLabel="Confirm make private"
        pending={false}
        requireMatch="eng"
        onConfirm={onConfirm}
      />,
    );

    await userEvent.click(screen.getByRole("button", { name: "Make private" }));
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "ENG");

    // The name of the domain, not a name that looks like it: no case folding
    // and no trimming, because the point of typing it is to have read it.
    const confirm = screen.getByRole("button", {
      name: "Confirm make private",
    });
    expect(confirm).toHaveAttribute("aria-disabled", "true");
    await userEvent.click(confirm);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("clears the typed name and hands focus back on Escape and on Keep", async () => {
    render(
      <DestructiveAction
        label="Unregister domain"
        confirmLabel="Confirm unregister"
        pending={false}
        requireMatch="eng"
        onConfirm={vi.fn()}
      />,
    );
    const trigger = screen.getByRole("button", { name: "Unregister domain" });

    await userEvent.click(trigger);
    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.keyboard("{Escape}");
    expect(
      screen.queryByRole("button", { name: "Confirm unregister" }),
    ).toBeNull();
    expect(document.activeElement).toBe(trigger);

    // Nothing carried over: arming it again starts from an empty field, so a
    // confirmation is never one press away from a name typed minutes ago.
    await userEvent.click(trigger);
    expect(screen.getByLabelText("Type eng to confirm")).toHaveValue("");

    await userEvent.type(screen.getByLabelText("Type eng to confirm"), "eng");
    await userEvent.click(screen.getByRole("button", { name: "Keep" }));
    expect(document.activeElement).toBe(trigger);
    await userEvent.click(trigger);
    expect(screen.getByLabelText("Type eng to confirm")).toHaveValue("");
  });

  it("lets a parent own the confirmation, for a route that arms it from elsewhere", async () => {
    const onConfirmingChange = vi.fn();
    const { rerender } = render(
      <DestructiveAction
        label="Unregister domain"
        confirmLabel="Confirm unregister"
        pending={false}
        requireMatch="eng"
        confirming={false}
        onConfirmingChange={onConfirmingChange}
        onConfirm={vi.fn()}
      />,
    );

    // The parent's flag, not the press, is what opens the second step: this
    // is how the command palette's own row asks the same question.
    expect(
      screen.queryByRole("button", { name: "Confirm unregister" }),
    ).toBeNull();
    rerender(
      <DestructiveAction
        label="Unregister domain"
        confirmLabel="Confirm unregister"
        pending={false}
        requireMatch="eng"
        confirming
        onConfirmingChange={onConfirmingChange}
        onConfirm={vi.fn()}
      />,
    );
    expect(
      screen.getByRole("button", { name: "Confirm unregister" }),
    ).toBeVisible();

    await userEvent.click(screen.getByRole("button", { name: "Keep" }));
    expect(onConfirmingChange).toHaveBeenCalledWith(false);
  });

  it("draws no confirm panel for a disabled action, even when a parent arms it", () => {
    render(
      <DestructiveAction
        label="Unregister domain"
        confirmLabel="Confirm unregister"
        pending={false}
        disabledReason="This instance is read only, so nothing here can be changed."
        confirming
        onConfirm={vi.fn()}
      />,
    );

    // The door is shown shut: the trigger with its reason, and no second
    // step behind it whoever asked for one.
    expect(
      screen.getByRole("button", { name: "Unregister domain" }),
    ).toHaveAttribute("aria-expanded", "false");
    expect(
      screen.queryByRole("button", { name: "Confirm unregister" }),
    ).toBeNull();
    expect(screen.queryByRole("button", { name: "Keep" })).toBeNull();
  });

  it("takes the focus back when the confirmation collapses under it", () => {
    const props = {
      label: "Unregister domain",
      confirmLabel: "Confirm unregister",
      pending: false,
      requireMatch: "eng",
      onConfirmingChange: vi.fn(),
      onConfirm: vi.fn(),
    };
    const { rerender } = render(
      <DestructiveAction {...props} confirming={false} />,
    );
    const trigger = screen.getByRole("button", { name: "Unregister domain" });
    rerender(<DestructiveAction {...props} confirming />);

    // A parent that collapses the confirmation - a refusal from the server,
    // which is exactly where the domain page's unregister lands - cannot
    // reach this control's trigger, and the focus would otherwise drop to the
    // document body with the buttons that held it.
    rerender(<DestructiveAction {...props} confirming={false} />);

    expect(document.activeElement).toBe(trigger);
  });

  it("gives the confirmation up when the reader moves to another control", async () => {
    render(
      <>
        <DestructiveAction
          label="Unregister domain"
          confirmLabel="Confirm unregister"
          pending={false}
          onConfirm={vi.fn()}
        />
        <button type="button">Elsewhere</button>
      </>,
    );

    await userEvent.click(
      screen.getByRole("button", { name: "Unregister domain" }),
    );
    await userEvent.click(screen.getByRole("button", { name: "Elsewhere" }));

    // Focus landed on something the reader chose, so the question is over:
    // this is the second press being abandoned rather than skipped. It goes
    // a moment after the click.
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Confirm unregister" }),
      ).toBeNull();
    });
  });

  it("keeps it when focus is parked on something out of the tab order", async () => {
    render(
      <>
        <DestructiveAction
          label="Unregister domain"
          confirmLabel="Confirm unregister"
          pending={false}
          onConfirm={vi.fn()}
        />
        <div tabIndex={-1} data-testid="container" />
      </>,
    );

    await userEvent.click(
      screen.getByRole("button", { name: "Unregister domain" }),
    );
    await userEvent.click(screen.getByTestId("container"));

    // A destination nothing can tab to is not a reader moving on: it is what
    // a dialog closing behind this one does on its way out, which is exactly
    // how the command palette leaves the row that armed this. Collapsing
    // there would eat the confirmation the palette route just opened.
    expect(
      screen.getByRole("button", { name: "Confirm unregister" }),
    ).toBeVisible();
  });

  it("draws no trigger of its own where the caller's own control is the trigger", async () => {
    const onConfirmingChange = vi.fn();
    render(
      <DestructiveAction
        label="Turn on direct sharing"
        confirmLabel="Turn on direct sharing"
        pending={false}
        hideTrigger
        confirming
        onConfirmingChange={onConfirmingChange}
        onConfirm={vi.fn()}
      />,
    );

    // The confirmation is already up, because the thing that armed it - the
    // policies card's own select - is outside this control. A trigger beside
    // it would be a second way of asking the same question.
    const buttons = screen
      .getAllByRole("button")
      .map((button) => button.textContent);
    expect(buttons).toEqual(["Turn on direct sharing", "Keep"]);

    await userEvent.click(screen.getByRole("button", { name: "Keep" }));
    // Giving up is the caller's to hear about: it owns the control that
    // armed this, and the focus that goes back to it.
    expect(onConfirmingChange).toHaveBeenCalledWith(false);
  });

  it("closes for a press elsewhere only after it, so the page does not move under it", async () => {
    render(
      <>
        <DestructiveAction
          label="Remove"
          confirmLabel="Confirm remove"
          pending={false}
          onConfirm={vi.fn()}
        />
        <button type="button">Below</button>
      </>,
    );
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    const below = screen.getByRole("button", { name: "Below" });
    const user = userEvent.setup();
    await user.pointer({ keys: "[MouseLeft>]", target: below });
    expect(below).toHaveFocus();
    expect(
      screen.getByRole("button", { name: "Confirm remove" }),
    ).toBeInTheDocument();
    await user.pointer({ keys: "[/MouseLeft]", target: below });
    await waitFor(() => {
      expect(
        screen.queryByRole("button", { name: "Confirm remove" }),
      ).toBeNull();
    });
    expect(below).toHaveFocus();
  });

  /** A question with a typed name, and a button below it. */
  function typedQuestion() {
    render(
      <>
        <DestructiveAction
          label="Remove"
          confirmLabel="Confirm remove"
          pending={false}
          requireMatch="eng"
          onConfirm={vi.fn()}
        />
        <button type="button">Below</button>
      </>,
    );
    return {
      below: screen.getByRole("button", { name: "Below" }),
      open: () => screen.queryByRole("button", { name: "Confirm remove" }),
    };
  }

  it("a press below a typed name closes the question only after it", async () => {
    const { below, open } = typedQuestion();
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    const field = screen.getByLabelText("Type eng to confirm");
    await userEvent.type(field, "eng");
    const user = userEvent.setup();
    // The browser sends the field's `change` before its `blur`.
    const changed = vi.fn();
    field.addEventListener("change", changed);
    below.addEventListener("mousedown", () => {
      fireEvent(field, new Event("change", { bubbles: true }));
    });
    await user.pointer({ keys: "[MouseLeft>]", target: below });
    expect(changed).toHaveBeenCalled();
    // Nor does a key held with the press end it, or a move while it is held.
    fireEvent.keyDown(below, { key: "Shift" });
    fireEvent.mouseMove(below, { buttons: 1 });
    await act(() => new Promise((resolve) => setTimeout(resolve, 20)));
    expect(open()).toBeInTheDocument();
    await user.pointer({ keys: "[/MouseLeft]", target: below });
    await waitFor(() => {
      expect(open()).toBeNull();
    });
    expect(below).toHaveFocus();
  });

  it("closes at the next move of the mouse when a press sent no mouseup", async () => {
    const { below, open } = typedQuestion();
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    await userEvent.pointer({ keys: "[MouseLeft>]", target: below });
    expect(open()).toBeInTheDocument();
    // A dragged link, a menu or the list of a select took the release.
    fireEvent.mouseMove(below, { buttons: 0 });
    await waitFor(() => {
      expect(open()).toBeNull();
    });
    expect(below).toHaveFocus();
  });

  it("stays armed when focus moves to an ancestor, as Safari does on a click", async () => {
    const onConfirm = vi.fn();
    render(
      <main tabIndex={0} data-testid="page">
        <DestructiveAction
          label="Make private"
          confirmLabel="Confirm make private"
          pending={false}
          onConfirm={onConfirm}
        />
      </main>,
    );

    await userEvent.click(screen.getByRole("button", { name: "Make private" }));
    const confirm = screen.getByRole("button", {
      name: "Confirm make private",
    });
    // Safari's mousedown on the button: the focus goes to the focusable
    // ancestor and the button never takes it.
    fireEvent.focusOut(confirm, { relatedTarget: screen.getByTestId("page") });
    expect(
      screen.getByRole("button", { name: "Confirm make private" }),
    ).toBeInTheDocument();

    await userEvent.click(confirm);
    expect(onConfirm).toHaveBeenCalled();
  });
});
