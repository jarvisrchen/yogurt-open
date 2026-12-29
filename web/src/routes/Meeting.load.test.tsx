/** A live meeting whose saved notes did not load: nothing typed or ended there may replace them. */
import { it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Routes, Route, useLocation } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { Editor } from "@tiptap/react";

vi.mock("../components/TranscriptDock", () => ({
  TranscriptDock: ({ meetingId }: { meetingId: string }) => <div data-testid="dock">{meetingId}</div>,
}));
vi.mock("../components/AskExperience", () => ({ AskExperience: () => null }));
vi.mock("../components/MicDevicePicker", () => ({ MicDevicePicker: () => null }));
vi.mock("../components/MicMuteToggle", () => ({ MicMuteToggle: () => null }));
vi.mock("../lib/ws", async (original) => ({
  ...(await original<typeof import("../lib/ws")>()),
  useSttError: () => ({ message: null, dismiss: () => {} }),
}));

const ID = "019f10a8-861c-7c61-b10f-cdf424b02b4d";
const server = vi.hoisted(() => ({ down: true, writes: [] as string[] }));
vi.mock("../lib/session", async () => {
  const { HttpError } = await import("../lib/httpError");
  const bearerJson = async (url: string, init?: RequestInit) => {
    if (init?.method) server.writes.push(`${init.method} ${url}`);
    if (url === `/api/meetings/${ID}`) {
      if (server.down) throw new HttpError(500, "500 Internal Server Error");
      return { id: ID, title: "Standup", started_at: 1000, notes_md: "saved", transcript_json: "[]", labels: [] };
    }
    if (url === "/api/meetings/active") return { id: ID, title: "Standup", started_at: 1000 };
    if (url === "/api/labels") return [];
    if (url === "/api/settings") return { providers: [], presets: [], general: {} };
    return {};
  };
  return {
    ensureSessionToken: () => Promise.resolve("t"),
    bearerJson,
    bearerFetch: async (url: string, init?: RequestInit) => new Response(JSON.stringify(await bearerJson(url, init))),
  };
});

import { Meeting } from "./Meeting";

const editor = () => (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;
const Post = () => <div data-testid="post">{JSON.stringify(useLocation().state)}</div>;
let qc: QueryClient;

beforeEach(async () => {
  server.down = true;
  server.writes = [];
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[`/meeting/${ID}`]}>
        <Routes>
          <Route path="/meeting/:id" element={<Meeting />} />
          <Route path="/meeting/:id/post" element={<Post />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
  await waitFor(() => expect(qc.getQueryState(["meetings", ID])?.status).toBe("error"));
});
afterEach(cleanup);

it("stays read-only and says so, while the recording and its transcript go on", async () => {
  expect(await screen.findByRole("alert")).toHaveTextContent("Could not load the notes");
  expect(editor().isEditable).toBe(false);
  expect(await screen.findByRole("button", { name: "Pause" })).toBeInTheDocument();
  expect(screen.getByTestId("dock")).toHaveTextContent(ID);
  await act(() => new Promise((r) => setTimeout(r, 1000)));
  expect(server.writes).toEqual([]);
});

it("Retry keeps the message while it fails, then opens the saved notes", async () => {
  fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
  expect(screen.getByRole("alert")).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("button", { name: "Retry" })).toBeEnabled());
  server.down = false;
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(editor().getText()).toBe("saved"));
  expect(editor().isEditable).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("a later failed refresh leaves loaded notes open", async () => {
  server.down = false;
  await act(() => qc.refetchQueries({ queryKey: ["meetings", ID] }));
  await waitFor(() => expect(editor().isEditable).toBe(true));
  server.down = true;
  await act(() => qc.refetchQueries({ queryKey: ["meetings", ID] }));
  await act(() => new Promise((r) => setTimeout(r, 50)));
  expect(qc.getQueryState(["meetings", ID])?.status).toBe("error");
  expect(editor().isEditable).toBe(true);
  expect(screen.queryByRole("alert")).toBeNull();
});

it("End stops the recording and does not enhance from empty notes", async () => {
  await screen.findByRole("button", { name: "Pause" });
  fireEvent.click(screen.getByTestId("end-meeting"));
  const state = JSON.parse((await screen.findByTestId("post")).textContent!);
  expect(server.writes).toEqual([`POST /api/meetings/${ID}/stop`]);
  expect(state.autoEnhance).toBeUndefined();
});
