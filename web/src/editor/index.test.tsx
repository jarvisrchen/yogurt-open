// YogurtEditor host contract: markdown the editor emits via `onChange` and
// gets handed straight back as `enrichedMarkdown` (MeetingPost keeps the
// tab's markdown in state) must NOT be re-applied with `setContent` -
// the markdown round-trip trims the trailing space you just typed, so
// spaces never landed in My notes.

import { act, render, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { YogurtEditor } from "./index";

function EchoHost() {
  const [md, setMd] = useState("hello");
  return (
    <YogurtEditor initialMarkdown="hello" enrichedMarkdown={md} onChange={setMd} />
  );
}

describe("YogurtEditor echo guard", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("keeps a trailing space when the host echoes onChange back as enrichedMarkdown", async () => {
    const { container } = render(<EchoHost />);
    const pm = container.querySelector(".ProseMirror") as HTMLElement;
    const text = pm.querySelector("p")!.firstChild as Text;
    // Mutate the contenteditable the way a keystroke does; ProseMirror's
    // DOMObserver turns the mutation into a transaction -> onChange.
    await act(async () => {
      text.data = "hello ";
      await new Promise((r) => setTimeout(r, 20));
    });
    await waitFor(() => {
      expect(pm.textContent).toBe("hello ");
    });
  });

  it("paints the first streaming snapshot immediately and flushes the final document once streaming ends", async () => {
    const { container, rerender } = render(
      <YogurtEditor initialMarkdown="" enrichedMarkdown="First bullet" editable={false} streaming={true} />,
    );
    const pm = container.querySelector(".ProseMirror") as HTMLElement;
    await waitFor(() => {
      expect(pm.textContent).toBe("First bullet");
    });

    rerender(
      <YogurtEditor initialMarkdown="" enrichedMarkdown="First bullet\n\nSecond bullet" editable={false} streaming={true} />,
    );
    rerender(
      <YogurtEditor initialMarkdown="" enrichedMarkdown="Final merged notes" editable={false} streaming={false} />,
    );
    await waitFor(() => {
      expect(pm.textContent).toBe("Final merged notes");
    });
  });

  it("coalesces rapid streaming snapshots and flushes the trailing update after the cadence", () => {
    vi.useFakeTimers();
    let clock = 1000;
    const nowSpy = vi.spyOn(performance, "now").mockImplementation(() => clock);
    const advance = (ms: number) => {
      clock += ms;
      act(() => {
        vi.advanceTimersByTime(ms);
      });
    };
    try {
      const { container, rerender } = render(
        <YogurtEditor initialMarkdown="" enrichedMarkdown="" editable={false} streaming={true} />,
      );
      const pm = container.querySelector(".ProseMirror") as HTMLElement;

      // An initial empty snapshot (while header lines stream) must not delay the first real text.
      advance(40);
      rerender(
        <YogurtEditor initialMarkdown="" enrichedMarkdown="First bullet" editable={false} streaming={true} />,
      );
      expect(pm.textContent).toBe("First bullet");

      // Rapid intermediate snapshots stay coalesced until the 120 ms cadence elapses.
      advance(40);
      rerender(
        <YogurtEditor initialMarkdown="" enrichedMarkdown={"First bullet\n\nSecond bullet"} editable={false} streaming={true} />,
      );
      expect(pm.textContent).toBe("First bullet");

      advance(40);
      rerender(
        <YogurtEditor initialMarkdown="" enrichedMarkdown={"First bullet\n\nThird bullet"} editable={false} streaming={true} />,
      );
      expect(pm.textContent).toBe("First bullet");

      advance(40);
      expect(pm.textContent).toBe("First bulletThird bullet");
    } finally {
      nowSpy.mockRestore();
    }
  });
});
