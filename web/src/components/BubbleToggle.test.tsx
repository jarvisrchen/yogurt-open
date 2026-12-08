import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor, fireEvent } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { BubbleToggle } from "./BubbleToggle";
import { setBubbleHidden } from "../lib/api/meetings";

vi.mock("../lib/api/meetings", async () => {
  const actual =
    await vi.importActual<typeof import("../lib/api/meetings")>("../lib/api/meetings");
  return { ...actual, setBubbleHidden: vi.fn() };
});

function renderToggle(hidden: boolean, onError = vi.fn()) {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  render(
    <QueryClientProvider client={qc}>
      <BubbleToggle meetingId="meeting-1" hidden={hidden} onError={onError} />
    </QueryClientProvider>,
  );
  return { onError };
}

describe("BubbleToggle", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("hides the bubble for this meeting on click", async () => {
    vi.mocked(setBubbleHidden).mockResolvedValue();
    renderToggle(false);
    const button = screen.getByRole("button", { name: "Hide the meeting bubble for this meeting" });
    expect(button).toHaveAttribute("aria-pressed", "false");
    fireEvent.click(button);
    await waitFor(() => expect(setBubbleHidden).toHaveBeenCalledWith("meeting-1", true));
  });

  it("shows it again on a second click", async () => {
    vi.mocked(setBubbleHidden).mockResolvedValue();
    renderToggle(true);
    const button = screen.getByRole("button", { name: "Hide the meeting bubble for this meeting" });
    expect(button).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(button);
    await waitFor(() => expect(setBubbleHidden).toHaveBeenCalledWith("meeting-1", false));
  });

  it("reports a failure to the page", async () => {
    vi.mocked(setBubbleHidden).mockRejectedValue(new Error("meeting is not currently recording"));
    const { onError } = renderToggle(false);
    fireEvent.click(screen.getByRole("button"));
    await waitFor(() =>
      expect(onError).toHaveBeenCalledWith("meeting is not currently recording"),
    );
  });
});
