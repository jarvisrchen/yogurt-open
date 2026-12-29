import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { announcePulled } from "../lib/pulledMeeting";

const history = vi.hoisted(() => vi.fn());
vi.mock("../lib/api", async (original) => ({
  ...(await original<typeof import("../lib/api")>()),
  fetchChatHistory: history,
}));
import { useChat } from "./useChat";

const row = (content: string) => ({ id: content, role: "assistant", content });
beforeEach(() => vi.stubGlobal("WebSocket", class { close() {} }));
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("a reconnect brings in missed chat, and keeps the chat of a meeting that is gone", async () => {
  history.mockResolvedValue([row("one")]);
  const { result } = renderHook(() => useChat("m1", "t"));
  const shown = () => result.current.messages.map((m) => m.content);
  await waitFor(() => expect(shown()).toEqual(["one"]));
  history.mockResolvedValue([row("one"), row("two")]);
  act(() => announcePulled(null));
  await waitFor(() => expect(shown()).toEqual(["one", "two"]));
  history.mockResolvedValue([]);
  await act(async () => announcePulled(null));
  expect(history).toHaveBeenCalledTimes(3);
  expect(shown()).toEqual(["one", "two"]);
});
