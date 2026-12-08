import { describe, it, expect, afterEach, beforeEach, vi } from "vitest";
import { render, screen, cleanup, within, fireEvent, act } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MeetingCard } from "./MeetingCard";
import type { MeetingSummary } from "../../lib/api/meetings";

const START = new Date("2026-06-25T14:45:00").getTime();

function meeting(over: Partial<MeetingSummary> = {}): MeetingSummary {
  return {
    id: "m1",
    title: "Standup",
    started_at: START,
    ended_at: null,
    starred: false,
    stt_engine: null,
    llm_model: null,
    has_enriched: false,
    labels: [],
    ...over,
  };
}

function renderCard(
  m: MeetingSummary,
  activeId?: string | null,
  archived = false,
  livePaused = false,
) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter>
        <MeetingCard meeting={m} activeId={activeId} archived={archived} livePaused={livePaused} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

afterEach(() => cleanup());

describe("MeetingCard — live-recording routing", () => {
  it("links to the live view and shows the recording indicator when it's the active recording", () => {
    const m = meeting({ id: "live-1" });
    renderCard(m, "live-1");

    expect(screen.getByRole("link")).toHaveAttribute("href", "/meeting/live-1");
    expect(screen.getByText("Recording")).toBeInTheDocument();
  });

  it("says Paused, without the pulse, while the active recording is paused", () => {
    const { container } = renderCard(meeting({ id: "live-1" }), "live-1", false, true);

    expect(screen.getByText("Paused")).toBeInTheDocument();
    expect(screen.queryByText("Recording")).toBeNull();
    expect(container.querySelector(".animate-recpulse")).toBeNull();
  });

  it("links to /post and shows normal meta when it's not the active recording", () => {
    const m = meeting({ id: "past-1" });
    renderCard(m, "live-1");

    expect(screen.getByRole("link")).toHaveAttribute("href", "/meeting/past-1/post");
    expect(screen.queryByText("Recording")).toBeNull();
  });

  it("links to /post when nothing is recording (activeId null/undefined)", () => {
    const m = meeting({ id: "past-2" });
    renderCard(m, null);

    expect(screen.getByRole("link")).toHaveAttribute("href", "/meeting/past-2/post");
    expect(screen.queryByText("Recording")).toBeNull();
  });
});

describe("MeetingCard — engine pill", () => {
  it("marks a starred card with its Unstar button alone", () => {
    const { container } = renderCard(meeting({ starred: true }));
    expect(screen.getByRole("button", { name: "Unstar meeting" })).toBeInTheDocument();
    expect(container.querySelectorAll("svg.lucide-star")).toHaveLength(1);
  });

  it("shows the LLM pill once the meeting has been enhanced", () => {
    renderCard(meeting({ id: "llm-1", llm_model: "gpt-5-mini" }));
    expect(screen.getByTestId("llm-pill")).toHaveTextContent(/^gpt-5-mini/);
  });

  it("shows no engine pill for a null stt_engine (pre-column meetings)", () => {
    renderCard(meeting({ id: "old-1", stt_engine: null }));
    expect(screen.queryByText(/Local|Cloud/)).toBeNull();
  });

  it("shows the model alone with the provider on hover", () => {
    renderCard(meeting({ id: "local-1", stt_engine: "local · small.en" }));
    expect(screen.getByTestId("engine-pill")).toHaveTextContent(/^small\.en/);
    expect(within(screen.getByTestId("engine-pill")).getByRole("tooltip")).toHaveTextContent(
      "Local small.en",
    );
  });

  it("keeps Cloud in the hover for a cloud stamp", () => {
    renderCard(meeting({ id: "cloud-1", stt_engine: "cloud · nova-3" }));
    expect(screen.getByTestId("engine-pill")).toHaveTextContent(/^nova-3/);
    expect(within(screen.getByTestId("engine-pill")).getByRole("tooltip")).toHaveTextContent(
      "Cloud nova-3",
    );
  });
});

describe("MeetingCard - actions menu", () => {
  it("lists Copy markdown and Reveal in Finder above Delete, and Pro's items only with Pro", () => {
    renderCard(meeting());
    fireEvent.click(screen.getByRole("button", { name: "Meeting actions" }));
    expect(screen.getAllByRole("menuitem").map((b) => b.textContent)).toEqual([
      "Copy markdown",
      "Reveal in Finder",
      "Delete",
    ]);
  });
});

describe("MeetingCard - copy link", () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  beforeEach(() => {
    writeText.mockClear();
    Object.assign(navigator, { clipboard: { writeText } });
  });

  it.each([
    ["past-1", null, "/meeting/past-1/post"],
    ["live-1", "live-1", "/meeting/live-1"],
  ])("copies the absolute link the row opens for %s", async (id, activeId, path) => {
    renderCard(meeting({ id }), activeId);
    const click = new MouseEvent("click", { bubbles: true, cancelable: true });
    await act(async () => {
      screen.getByRole("button", { name: "Copy meeting URL" }).dispatchEvent(click);
    });
    expect(writeText).toHaveBeenCalledWith(`${window.location.origin}${path}`);
    // A default left in place would follow the row's link and open the meeting.
    expect(click.defaultPrevented).toBe(true);
  });
});

describe("MeetingCard - row layout", () => {
  it("shows three labels and folds the rest into a +N chip that names them", () => {
    const labels = ["Design", "Hiring", "Q4", "Onsite", "Follow-up"].map((name, i) => ({
      id: `l${i}`,
      name,
      color: "blue",
      position: i,
      updated_at: 0,
    }));
    renderCard(meeting({ labels }));
    expect(screen.getByText("Q4")).toBeInTheDocument();
    expect(screen.queryByText("Onsite")).toBeNull();
    const more = screen.getByTitle("Onsite, Follow-up");
    expect(more).toHaveTextContent("+2 more labels: Onsite, Follow-up");
  });

  it("orders the row actions link, labels, star, menu, which is also their tab order", () => {
    renderCard(meeting());
    expect(screen.getAllByRole("button").map((b) => b.getAttribute("aria-label"))).toEqual([
      "Copy meeting URL",
      "Edit labels",
      "Star meeting",
      "Meeting actions",
    ]);
  });
});
