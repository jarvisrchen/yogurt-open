import { describe, it, expect, vi, beforeEach } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Navigate, Route, Routes } from "react-router";
import { Settings } from "./Settings";
import type { SettingsView } from "../lib/api/settings";

vi.mock("../lib/api/settings", () => {
  const fixture: SettingsView = {
    general: {
      port: 7878,
      open_browser_on_start: true,
      audio_input_device: "",
      first_run_completed: true,
      stt_provider: "cloud",
      stt_model: "small.en",
      meeting_detection: true,
      meeting_detection_focus: true,
      meeting_auto_stop: true,
      meeting_bubble: true,
      live_recap: true,
      live_recap_placement: "dock",
      voice_enabled: false,
      voice_hotkey: "fn",
      voice_retention: "30d",
      voice_cleanup: false,
      voice_cleanup_provider: "builtin",
      voice_stt_model: "",
      voice_input_device: "",
    },
    providers: [
      {
        id: "01HXXXXXXXXXXXXXXXXXXXXXXX",
        name: "Local Ollama",
        base_url: "http://localhost:11434/v1",
        model: "llama3.1:8b",
        is_active: true,
        created_at: 1719360000,
        api_key_masked: "••••WXYZ",
        adapter: "http",
        cli_model: "",
        has_model_catalog: true,
      },
    ],
    presets: [],
    deepgram_key_masked: null,
    paths: {
      data_dir: "~/.yogurt",
      keys: "~/.yogurt/keys.json",
      notes: "~/.yogurt/notes",
    },
  };
  return {
    useSettings: () => ({ data: fixture }),
    settingsApi: {
      get: vi.fn().mockResolvedValue(fixture),
      patch: vi.fn(),
      createProvider: vi.fn(),
      updateProvider: vi.fn(),
      deleteProvider: vi.fn(),
      activateProvider: vi.fn(),
      setProviderKey: vi.fn(),
      setSttKey: vi.fn(),
    },
    audioApi: {
      devices: vi.fn().mockResolvedValue([]),
      outputDevices: vi.fn().mockResolvedValue([]),
    },
  };
});

function makeQc() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
}

function renderAt(initialEntry: string) {
  const qc = makeQc();
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[initialEntry]}>
        <Routes>
          <Route
            path="/settings"
            element={<Navigate to="/settings/transcription" replace />}
          />
          <Route path="/settings/:section" element={<Settings />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("Settings routing", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("jumps to matching controls across sections and within the current one", async () => {
    renderAt("/settings/audio");
    await screen.findByText("Input device");
    const input = screen.getByRole("combobox", { name: "Search settings" });
    fireEvent.change(input, { target: { value: "DARK mode" } });
    fireEvent.click(screen.getByRole("option", { name: "Appearance General" }));
    await screen.findByText("Open browser on start");
    expect(document.activeElement).toHaveAttribute("id", "setting-appearance");
    expect(input).toHaveValue("");

    fireEvent.change(input, { target: { value: "meeting detection" } });
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(screen.getByRole("option", { selected: true })).toHaveTextContent("Bring app to front");
    fireEvent.keyDown(input, { key: "Enter" });
    expect(document.activeElement).toHaveAttribute("id", "setting-focus");
    expect(screen.getByRole("button", { name: "General" })).toHaveAttribute("aria-current", "page");
  });

  it("selects an exact section before an alias in another section", async () => {
    renderAt("/settings/audio");
    await screen.findByText("Input device");
    const input = screen.getByRole("combobox", { name: "Search settings" });
    fireEvent.change(input, { target: { value: "model" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(await screen.findByRole("heading", { name: "Model" })).toBeInTheDocument();
  });

  it("clears empty and matching results without navigating", async () => {
    renderAt("/settings/general");
    await screen.findByText("Open browser on start");
    const input = screen.getByRole("combobox", { name: "Search settings" });
    fireEvent.change(input, { target: { value: "missing setting" } });
    expect(screen.getByRole("status")).toHaveTextContent("No matching settings");
    fireEvent.keyDown(input, { key: "Escape" });
    expect(input).toHaveValue("");
    fireEvent.change(input, { target: { value: "mic" } });
    fireEvent.click(screen.getByRole("button", { name: "Clear search" }));
    expect(input).toHaveFocus();
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(screen.getByRole("heading", { name: "General" })).toBeInTheDocument();
  });

  it("/settings/model renders the Model section", async () => {
    renderAt("/settings/model");
    expect(
      await screen.findByRole("heading", { name: /^model$/i }),
    ).toBeInTheDocument();
  });

  it("/settings/transcription renders the Transcription section", async () => {
    renderAt("/settings/transcription");
    expect(
      await screen.findByRole("heading", { name: /^transcription$/i }),
    ).toBeInTheDocument();
  });

  it("/settings/audio renders the Audio section", async () => {
    renderAt("/settings/audio");
    expect(
      await screen.findByRole("heading", { name: /^audio$/i }),
    ).toBeInTheDocument();
  });

  it("/settings/general renders the General section", async () => {
    renderAt("/settings/general");
    expect(
      await screen.findByRole("heading", { name: /^general$/i }),
    ).toBeInTheDocument();
  });

  it("clicking a sidebar tab changes the rendered pane", async () => {
    renderAt("/settings/model");
    expect(
      await screen.findByRole("heading", { name: /^model$/i }),
    ).toBeInTheDocument();

    const audioTab = await screen.findByRole("button", { name: /^audio$/i });
    fireEvent.click(audioTab);

    expect(
      await screen.findByRole("heading", { name: /^audio$/i }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /^model$/i })).toBeNull();
  });

  it("/settings redirects to /settings/transcription", () => {
    renderAt("/settings");
    return screen
      .findByRole("heading", { name: /^transcription$/i })
      .then(() => undefined);
  });

  it("refresh on /settings/transcription keeps the user on the same surface", async () => {
    // refresh = a new render at the same URL. Guard against the bug where
    // a refresh on /settings/transcription bounced the user back to model.
    const first = renderAt("/settings/transcription");
    expect(
      await screen.findByRole("heading", { name: /^transcription$/i }),
    ).toBeInTheDocument();
    first.unmount();

    renderAt("/settings/transcription");
    expect(
      await screen.findByRole("heading", { name: /^transcription$/i }),
    ).toBeInTheDocument();
    expect(screen.queryByRole("heading", { name: /^model$/i })).toBeNull();
  });
});
