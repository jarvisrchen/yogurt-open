/** One meeting page can lead straight to another: nothing of the first may show in, or be saved to, the second. */
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { MemoryRouter, Routes, Route, Outlet, useLocation, useNavigate, type NavigateFunction } from "react-router";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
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

const server = vi.hoisted(() => ({
  rows: {} as Record<string, Record<string, unknown>>,
  writes: [] as string[],
  active: null as string | null,
  detected: false,
  failSaves: false,
}));
vi.mock("../lib/session", async () => {
  const { HttpError } = await import("../lib/httpError");
  const bearerJson = async (url: string, init?: RequestInit): Promise<unknown> => {
    const path = url.replace("/api/meetings", "");
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
    if (init?.method) server.writes.push([init.method, path, body.notes_md].filter((x) => x !== undefined).join(" "));
    if (path === "" && init?.method === "POST") return server.rows.B;
    if (path === "/active") return server.active && { id: server.active, title: "Live", started_at: 1 };
    if (path === "/detected") return server.detected ? { window_id: 7, app: "Zoom" } : null;
    const [, id, action] = /^\/([AB])(\/\w+)?$/.exec(path) ?? [];
    if (id && !action) {
      if (init?.method === "PATCH") {
        if (id === "A" && server.failSaves) throw new HttpError(404, "404 Not Found");
        Object.assign(server.rows[id], body);
      }
      return { ...server.rows[id] };
    }
    if (action === "/start") server.active = id;
    if (action === "/stop") server.active = null;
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

import { Meeting } from "./Meeting";
import { MeetingPost } from "./MeetingPost";
import { RecordingPill } from "../components/RecordingPill";
import { MeetingDetectedBanner } from "../components/MeetingDetectedBanner";

const editor = () => (document.querySelector(".ProseMirror") as unknown as { editor: Editor }).editor;
const type = (text: string) => act(() => void editor().chain().setTextSelection(editor().state.doc.content.size - 1).insertContent(text).run());
const shows = (text: string) => waitFor(() => expect(editor().getText()).toBe(text));
// Not inside act(), which would hold back every re-render until the wait is over.
const wait = (ms: number) => {
  const end = Date.now() + ms;
  return waitFor(() => expect(Date.now()).toBeGreaterThan(end), { timeout: ms + 1000 });
};
const saves = () => server.writes.filter((w) => w.startsWith("PATCH"));

let go: NavigateFunction;
let location: ReturnType<typeof useLocation>;
const Shell = () => {
  go = useNavigate();
  location = useLocation();
  return (
    <>
      <RecordingPill />
      <MeetingDetectedBanner />
      <Outlet />
    </>
  );
};
const open = (path: string, post = <p>post page</p>) =>
  render(
    <StrictMode>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <MemoryRouter initialEntries={[path]}>
          <Routes>
            <Route element={<Shell />}>
              <Route path="/meeting/new" element={<Meeting />} />
              <Route path="/meeting/:id" element={<Meeting />} />
              <Route path="/meeting/:id/post" element={post} />
            </Route>
          </Routes>
        </MemoryRouter>
      </QueryClientProvider>
    </StrictMode>,
  );

beforeEach(() => {
  const row = { started_at: 1, transcript_json: "[]", labels: [], starred: false };
  server.rows = {
    A: { ...row, id: "A", title: "Alpha", notes_md: "alpha", enriched_md: "alpha enhanced" },
    B: { ...row, id: "B", title: "Bravo", notes_md: "bravo", enriched_md: "bravo enhanced" },
  };
  server.writes = [];
  server.active = null;
  server.detected = false;
  server.failSaves = false;
});
afterEach(cleanup);

describe("from one live meeting to another", () => {
  const pill = async () => fireEvent.click(await screen.findByRole("button", { name: "Return to recording" }));
  const banner = async () => {
    const prompt = (await screen.findByText("Zoom")).closest<HTMLElement>("[role=status]")!;
    fireEvent.click(within(prompt).getByRole("button", { name: "Start recording" }));
    await waitFor(() => expect(location.pathname).toBe("/meeting/B"));
  };

  it("shows and saves B's own notes after an untouched A", async () => {
    server.active = "B";
    open("/meeting/A");
    await shows("alpha");
    await pill();
    await shows("bravo");
    type(" more");
    await wait(1000);
    expect(saves()).toEqual(["PATCH /B bravo more"]);
  });

  it("shows and saves B's own notes after a saved edit in A", async () => {
    server.active = "B";
    open("/meeting/A");
    await shows("alpha");
    type(" typed");
    await waitFor(() => expect(saves()).toEqual(["PATCH /A alpha typed"]), { timeout: 2000 });
    await pill();
    await shows("bravo");
    type(" more");
    await wait(1000);
    expect(saves()).toEqual(["PATCH /A alpha typed", "PATCH /B bravo more"]);
  });

  it("saves to A what was typed there just before leaving, and shows it on return", async () => {
    server.active = "B";
    open("/meeting/A");
    await shows("alpha");
    type(" typed");
    await pill();
    await shows("bravo");
    await wait(1000);
    expect(new Set(saves())).toEqual(new Set(["PATCH /A alpha typed"]));
    expect(server.rows.B.notes_md).toBe("bravo");
    await act(async () => go("/meeting/A"));
    await shows("alpha typed");
  });

  it("saves nothing to B when A's own save fails", async () => {
    server.detected = true;
    server.failSaves = true;
    server.rows.B.notes_md = "";
    open("/meeting/A");
    await shows("alpha");
    type(" typed");
    await waitFor(() => expect(saves()).toHaveLength(1), { timeout: 2000 });
    await banner();
    await shows("");
    await wait(1000);
    expect(saves().filter((w) => w.includes("/B"))).toEqual([]);
  });

  it("End on B enhances B's notes", async () => {
    server.active = "B";
    open("/meeting/A");
    await shows("alpha");
    type(" typed");
    await pill();
    await screen.findByText("Bravo");
    fireEvent.click(screen.getByTestId("end-meeting"));
    await screen.findByText("post page");
    expect(location.state).toMatchObject({ autoEnhance: { notes_md: "bravo", title: "Bravo" } });
  });

  it("the Start banner records B", async () => {
    server.detected = true;
    open("/meeting/A");
    await shows("alpha");
    await banner();
    await wait(100);
    expect(server.writes.filter((w) => w.endsWith("/start"))).toEqual(["POST /B/start"]);
  });
});

it("/meeting/new creates and records one meeting, and coming Back to it records nothing", async () => {
  open("/meeting/new");
  await waitFor(() => expect(server.active).toBe("B"));
  await wait(100);
  const once = ["POST ", "POST /B/start"];
  expect(server.writes).toEqual(once);
  expect(location.pathname).toBe("/meeting/B");
  server.active = null;
  await act(async () => go("/meeting/A"));
  await shows("alpha");
  await act(async () => go(-1));
  await shows("bravo");
  await wait(100);
  expect(server.writes).toEqual(once);
});

describe("from one post page to another", () => {
  const openNotes = async () => {
    open("/meeting/A/post", <MeetingPost />);
    await shows("alpha enhanced");
    fireEvent.click(screen.getByRole("tab", { name: "My notes" }));
    await shows("alpha");
  };
  const toB = () => act(async () => go("/meeting/B/post"));

  it("shows B's own documents", async () => {
    open("/meeting/A/post", <MeetingPost />);
    await shows("alpha enhanced");
    await toB();
    await shows("bravo enhanced");
  });

  it("saves to A what was typed there just before leaving", async () => {
    await openNotes();
    type(" typed");
    await toB();
    await wait(1300);
    expect(new Set(saves())).toEqual(new Set(["PATCH /A alpha typed"]));
  });

  it("saves nothing to B when A's own save fails", async () => {
    server.failSaves = true;
    await openNotes();
    type(" typed");
    await waitFor(() => expect(saves()).toHaveLength(1), { timeout: 2000 });
    await toB();
    await wait(200);
    cleanup();
    expect(saves().filter((w) => w.includes("/B"))).toEqual([]);
  });
});
