import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, cleanup, fireEvent } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { MemoryRouter } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Sidebar } from "./Sidebar";
import {
  useCreateLabel,
  useDeleteLabel,
  useLabels,
  useReorderLabels,
  useUpdateLabel,
} from "../../lib/api/labels";
import { useCreateMeeting } from "../../lib/api/meetings";
import { settingsApi } from "../../lib/api/settings";
import { LABEL_SORT_KEY } from "../../lib/labelSort";

vi.mock("../../lib/api/labels", async (importOriginal) => ({
  isArchivedLabel: (await importOriginal<typeof import("../../lib/api/labels")>()).isArchivedLabel,
  useLabels: vi.fn(),
  useUpdateLabel: vi.fn(),
  useDeleteLabel: vi.fn(),
  useCreateLabel: vi.fn(),
  useReorderLabels: vi.fn(),
}));

vi.mock("../../lib/api/meetings", () => ({
  useCreateMeeting: vi.fn(),
}));

const entitlements = vi.hoisted(() => ({ pro: false }));
vi.mock("../../lib/entitlements", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../lib/entitlements")>()),
  useEntitlements: () => ({ pro: entitlements.pro, loading: false }),
}));

vi.mock("../../lib/api/settings", () => ({
  settingsApi: { get: vi.fn() },
}));

afterEach(() => {
  cleanup();
  entitlements.pro = false;
  localStorage.removeItem(LABEL_SORT_KEY);
});

function renderSidebar(path = "/") {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[path]}>
        <Sidebar />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("Sidebar — Labels section", () => {
  it("renders labels with counts and links to /label/:id", () => {
    vi.mocked(useLabels).mockReturnValue({
      data: [
        { id: "l1", name: "Sales", color: "blue", meeting_count: 3, archived_count: 0 },
        { id: "l2", name: "Support", color: "matcha", meeting_count: 0, archived_count: 0 },
      ],
    } as unknown as ReturnType<typeof useLabels>);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    expect(screen.getByText("Sales")).toBeInTheDocument();
    expect(screen.getByText("3")).toBeInTheDocument();
    expect(screen.getByText("Support")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: /Sales/ })).toHaveAttribute(
      "href",
      "/label/l1",
    );
  });

  it("opens the row menu from the kebab without navigating", () => {
    vi.mocked(useLabels).mockReturnValue({
      data: [{ id: "l1", name: "Sales", color: "blue", meeting_count: 3, archived_count: 0 }],
    } as unknown as ReturnType<typeof useLabels>);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    fireEvent.click(screen.getByRole("button", { name: "Sales label options" }));
    expect(screen.getByRole("menuitem", { name: "Rename" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Delete" })).toBeInTheDocument();
    const menu = screen.getByRole("menu");
    expect(menu.parentElement?.parentElement?.className).not.toMatch(/overflow/);

  });

  it("commits a valid custom hex on Enter but not an invalid one on blur", () => {
    vi.mocked(useLabels).mockReturnValue({
      data: [{ id: "l1", name: "Sales", color: "blue", meeting_count: 3, archived_count: 0 }],
    } as unknown as ReturnType<typeof useLabels>);
    const mutate = vi.fn();
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate,
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    fireEvent.click(screen.getByRole("button", { name: "Sales label options" }));
    const hexInput = screen.getByRole("textbox", { name: "Custom label color hex" });

    fireEvent.change(hexInput, { target: { value: "not-a-color" } });
    fireEvent.blur(hexInput);
    expect(mutate).not.toHaveBeenCalled();

    fireEvent.change(hexInput, { target: { value: "#A3C9FF" } });
    fireEvent.keyDown(hexInput, { key: "Enter" });
    expect(mutate).toHaveBeenCalledWith({ id: "l1", color: "#A3C9FF" });
  });

  it("shows a muted line when there are no labels", () => {
    vi.mocked(useLabels).mockReturnValue({ data: [] } as unknown as ReturnType<
      typeof useLabels
    >);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    expect(screen.getByText("No labels yet")).toBeInTheDocument();
  });

  it("without Pro and with five labels, + shows the count and a Pro link in place of the input", () => {
    vi.mocked(useLabels).mockReturnValue({
      data: [1, 2, 3, 4, 5].map((n) => ({ id: `l${n}`, name: `Label ${n}`, color: "blue", meeting_count: 1, archived_count: 0 })),
    } as unknown as ReturnType<
      typeof useLabels
    >);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    const mutate = vi.fn();
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate,
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    fireEvent.click(screen.getByRole("button", { name: "New label" }));
    expect(screen.getByTestId("label-cap")).toHaveTextContent("5 of 5 labels");
    expect(screen.queryByPlaceholderText("Label name")).not.toBeInTheDocument();
    expect(screen.getAllByRole("link", { name: /Label \d/ })).toHaveLength(5);
    fireEvent.click(screen.getByRole("button", { name: "New label" }));
    expect(screen.queryByTestId("label-cap")).not.toBeInTheDocument();
  });

  it("creates a label via the + affordance", () => {
    vi.mocked(useLabels).mockReturnValue({ data: [] } as unknown as ReturnType<
      typeof useLabels
    >);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    const mutate = vi.fn();
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate,
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    expect(screen.queryByPlaceholderText("Label name")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "New label" }));
    const input = screen.getByPlaceholderText("Label name");

    fireEvent.change(input, { target: { value: "  Sales  " } });
    fireEvent.keyDown(input, { key: "Enter" });

    expect(mutate).toHaveBeenCalledWith({ name: "Sales" }, expect.anything());
    expect(screen.queryByPlaceholderText("Label name")).not.toBeInTheDocument();
  });

  it("closes the new-label input on Escape without creating", () => {
    vi.mocked(useLabels).mockReturnValue({ data: [] } as unknown as ReturnType<
      typeof useLabels
    >);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    const mutate = vi.fn();
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate,
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    fireEvent.click(screen.getByRole("button", { name: "New label" }));
    const input = screen.getByPlaceholderText("Label name");
    fireEvent.change(input, { target: { value: "Draft" } });
    fireEvent.keyDown(input, { key: "Escape" });

    expect(mutate).not.toHaveBeenCalled();
    expect(screen.queryByPlaceholderText("Label name")).not.toBeInTheDocument();
  });

  it("drags a label to a new position in Custom mode and calls reorder", () => {
    localStorage.setItem(LABEL_SORT_KEY, "custom");
    vi.mocked(useLabels).mockReturnValue({
      data: [
        { id: "l1", name: "Sales", color: "blue", meeting_count: 3, archived_count: 0, position: 0, updated_at: 1 },
        { id: "l2", name: "Support", color: "matcha", meeting_count: 0, archived_count: 0, position: 1, updated_at: 2 },
        { id: "l3", name: "Zeta", color: "straw", meeting_count: 0, archived_count: 0, position: 2, updated_at: 3 },
        { id: "l4", name: "Old", color: "slate", meeting_count: 2, archived_count: 2, position: 3, updated_at: 4 },
      ],
    } as unknown as ReturnType<typeof useLabels>);
    vi.mocked(useUpdateLabel).mockReturnValue({
      mutate: vi.fn(),
    } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    const reorder = vi.fn();
    vi.mocked(useReorderLabels).mockReturnValue({
      mutate: reorder,
    } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);

    renderSidebar();

    const wrapperOf = (name: string) =>
      screen.getByText(name).closest('[draggable="true"]') as HTMLElement;

    fireEvent.dragStart(wrapperOf("Zeta"));
    fireEvent.dragOver(wrapperOf("Sales"));
    fireEvent.drop(wrapperOf("Sales"));

    expect(reorder).toHaveBeenCalledWith(["l3", "l1", "l2", "l4"]);

    localStorage.removeItem(LABEL_SORT_KEY);
  });
});

describe("Sidebar — labels past the first ten", () => {
  function mockLabels(n: number, createLabel = vi.fn()) {
    vi.mocked(useLabels).mockReturnValue({
      data: Array.from({ length: n }, (_, i) => ({
        id: `l${i + 1}`,
        name: `Label ${String(i + 1).padStart(2, "0")}`,
        color: "blue",
        meeting_count: 0,
        archived_count: 0,
        position: i,
        updated_at: i,
      })),
    } as unknown as ReturnType<typeof useLabels>);
    vi.mocked(useUpdateLabel).mockReturnValue({ mutate: vi.fn() } as unknown as ReturnType<typeof useUpdateLabel>);
    vi.mocked(useDeleteLabel).mockReturnValue({
      mutate: vi.fn(),
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useDeleteLabel>);
    vi.mocked(useCreateMeeting).mockReturnValue({
      mutateAsync: vi.fn(),
      isPending: false,
    } as unknown as ReturnType<typeof useCreateMeeting>);
    vi.mocked(useCreateLabel).mockReturnValue({
      mutate: createLabel,
      isPending: false,
    } as unknown as ReturnType<typeof useCreateLabel>);
    vi.mocked(useReorderLabels).mockReturnValue({ mutate: vi.fn() } as unknown as ReturnType<typeof useReorderLabels>);
    vi.mocked(settingsApi.get).mockResolvedValue({ providers: [] } as never);
  }
  const labelLinks = () => screen.getAllByRole("link", { name: /Label \d\d/ });

  it("shows ten labels and folds the rest behind Show more", () => {
    mockLabels(11);
    renderSidebar();

    expect(labelLinks()).toHaveLength(10);
    const toggle = screen.getByRole("button", { name: "Show more, 1 label" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");

    fireEvent.click(toggle);
    expect(labelLinks()).toHaveLength(11);
    expect(screen.getByRole("button", { name: "Show less" })).toHaveAttribute("aria-expanded", "true");
  });

  it("has no toggle with ten labels or fewer", () => {
    mockLabels(10);
    renderSidebar();

    expect(labelLinks()).toHaveLength(10);
    expect(screen.queryByRole("button", { name: /Show (more|less)/ })).not.toBeInTheDocument();
  });

  it("opens the fold on arrival at a label past the first ten, and lets it close there", () => {
    mockLabels(12);
    renderSidebar("/label/l12");

    expect(screen.getByRole("link", { name: /Label 12/ })).toHaveAttribute("aria-current", "page");
    const toggle = screen.getByRole("button", { name: "Show less" });
    fireEvent.click(toggle);
    expect(screen.getByRole("button", { name: "Show more, 2 labels" })).toHaveAttribute("aria-expanded", "false");
  });

  function addLabel(name: string) {
    fireEvent.click(screen.getByRole("button", { name: "New label" }));
    const input = screen.getByPlaceholderText("Label name");
    fireEvent.change(input, { target: { value: name } });
    fireEvent.keyDown(input, { key: "Enter" });
  }
  // Answers like the server: a taken name, matched without case, returns the existing label.
  const createAnswering = (existing: { id: string; name: string; position: number }) =>
    vi.fn((vars: { name: string }, opts: { onSuccess: (l: unknown) => void }) =>
      opts.onSuccess(
        vars.name.toLowerCase() === existing.name.toLowerCase()
          ? { ...existing, color: "blue", updated_at: existing.position }
          : { id: `new-${vars.name}`, name: vars.name, color: "blue", position: 99, updated_at: 99 },
      ),
    );

  it("opens the fold for a new label that sorts past the first ten", () => {
    entitlements.pro = true;
    mockLabels(11, createAnswering({ id: "l1", name: "Label 01", position: 0 }));
    renderSidebar();

    addLabel("Label 00");
    expect(screen.getByRole("button", { name: "Show more, 1 label" })).toHaveAttribute("aria-expanded", "false");
    addLabel("Zulu");
    expect(screen.getByRole("button", { name: "Show less" })).toHaveAttribute("aria-expanded", "true");
  });

  it("keeps the fold shut when a taken name answers a label in the first ten", () => {
    entitlements.pro = true;
    localStorage.setItem(LABEL_SORT_KEY, "custom");
    mockLabels(11, createAnswering({ id: "l3", name: "Label 03", position: 2 }));
    renderSidebar();

    addLabel("label 03");
    expect(screen.getByRole("button", { name: "Show more, 1 label" })).toHaveAttribute("aria-expanded", "false");
  });
});
