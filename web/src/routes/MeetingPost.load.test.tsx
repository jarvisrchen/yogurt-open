/** What the pages may do while a meeting's saved notes are not there yet. */
import { it, expect, vi, beforeEach, afterEach } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Routes, Route, useNavigate, type NavigateFunction } from "react-router";
import { QueryClient, QueryClientProvider, onlineManager } from "@tanstack/react-query";
import type { Editor } from "@tiptap/react";

vi.mock("../components/TranscriptDock", () => ({ TranscriptDock: () => null }));
vi.mock("../components/AskExperience", () => ({ AskExperience: () => null }));
vi.mock("../components/MicDevicePicker", () => ({ MicDevicePicker: () => null }));
vi.mock("../components/MicMuteToggle", () => ({ MicMuteToggle: () => null }));
vi.mock("../lib/ws", async (original) => ({
  ...(await original<typeof import("../lib/ws")>()),
  useSttError: () => ({ message: null, dismiss: () => {} }),
  useEnhanceProgress: () => ({ enhancing: false, phase: null, chars: null, text: null, errorMessage: null }),
}));

const server = vi.hoisted(() => ({ down: false, hold: null as Promise<void> | null, patches: [] as unknown[] }));
vi.mock("../lib/session", async () => {
  const { HttpError } = await import("../lib/httpError");
  const bearerJson = async (url: string, init?: RequestInit) => {
    if (url === "/api/meetings/A") {
      if (init?.method === "PATCH") server.patches.push(init.body);
      await server.hold;
      if (server.down) throw new HttpError(500, "500 Internal Server Error");
      return { id: "A", title: "Standup", started_at: 1000, notes_md: "saved", enriched_md: "", transcript_json: "[]", labels: [] };
    }
    if (url === "/api/meetings/A/enhance") return { enriched_md: "", too_short: true, kept_snapshots: true };
    if (url === "/api/meetings/active") return null;
    if (url === "/api/labels") return [];
    if (url === "/api/settings") return { providers: [], presets: [], general: {} };
    if (url === "/api/license") return { license: null };
    return {};
  };
  return {
    ensureSessionToken: () => Promise.resolve("t"),
    bearerJson,
    bearerFetch: async (url: string, init?: RequestInit) => new Response(JSON.stringify(await bearerJson(url, init))),
  };
});

import { announcePulled } from "../lib/pulledMeeting";
import { queryClient } from "../lib/queryClient";
import { Meeting } from "./Meeting";
import { MeetingPost } from "./MeetingPost";

const editor = () => (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;
let go: NavigateFunction;
function Go() {
  go = useNavigate();
  return null;
}
const open = (path: string, state?: unknown) => {
  const { queries, mutations } = queryClient.getDefaultOptions();
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { ...queries, retry: false }, mutations } })}>
      <MemoryRouter initialEntries={[{ pathname: path, state }]}>
        <Go />
        <Routes>
          <Route path="/" element={<p>home</p>} />
          <Route path="/meeting/:id" element={<Meeting />} />
          <Route path="/meeting/:id/post" element={<MeetingPost />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
};

beforeEach(() => Object.assign(server, { down: false, hold: null, patches: [] }));
afterEach(() => {
  cleanup();
  onlineManager.setOnline(true);
});

it.each(["/meeting/A", "/meeting/A/post"])("%s opens its notes with the network off", async (path) => {
  onlineManager.setOnline(false);
  open(path);
  await waitFor(() => expect(editor().getText()).toBe("saved"));
  expect(editor().isEditable).toBe(true);
});

it("the post page keeps notes it could not load read-only", async () => {
  server.down = true;
  open("/meeting/A/post");
  await screen.findByRole("alert");
  fireEvent.click(screen.getByRole("tab", { name: "My notes" }));
  await waitFor(() => expect(editor()).toBeTruthy());
  expect(editor().isEditable).toBe(false);
  await act(async () => go("/"));
  expect(server.patches).toEqual([]);
});

it("notes open after a short End that kept its snapshots answers before the first load", async () => {
  let answer = () => {};
  server.hold = new Promise((r) => (answer = r));
  open("/meeting/A/post", { autoEnhance: { notes_md: "" } });
  await act(() => new Promise((r) => setTimeout(r, 50)));
  await act(async () => answer());
  await waitFor(() => expect(editor().getText()).toBe("saved"));
  expect(editor().isEditable).toBe(true);
});

it("a deletion that arrives during the first load keeps its notice", async () => {
  let answer = () => {};
  server.hold = new Promise((r) => (answer = r));
  open("/meeting/A/post");
  await act(() => new Promise((r) => setTimeout(r, 50)));
  act(() => announcePulled({ written: [], deleted: ["A"] }));
  await act(async () => answer());
  await waitFor(() => expect(editor().getText()).toBe("saved"));
  expect(screen.getByRole("alert")).toHaveTextContent("deleted on another Mac");
  expect(editor().isEditable).toBe(false);
});
