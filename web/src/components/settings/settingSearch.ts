import type { SettingsView } from "../../lib/api/settings";

type Entry = [target: string, label: string, aliases?: string, available?: boolean];

const sectionAliases: Record<string, string> = {
  transcription: "speech to text stt",
  model: "llm provider endpoint base url openai compatible",
  audio: "system audio",
  voice: "dictation",
  import: "granola api key meetings notes transcripts",
  about: "version updates release notes website homebrew",
  cloud: "supabase vercel phone android connect two-way between macs pin",
  license: "pro activation purchase",
};

export function searchSettings(
  sections: { id: string; label: string }[],
  query: string,
  settings?: SettingsView,
) {
  const providerKey = !!settings?.providers.some(p => p.is_active && p.adapter === "http");
  const rows: Record<string, Entry[]> = {
    transcription: [
      ["cloud", "Cloud transcription", "deepgram stt"],
      ["deepgram", "Deepgram API key"],
      ["local", "Local transcription", "offline whisper parakeet stt download model"],
    ],
    model: [
      ["provider-key", "Provider API key", "test", providerKey],
      ["preset", "Clone a preset", "add provider openai ollama openrouter anthropic"],
    ],
    audio: [
      ["input", "Input device", "meeting microphone mic"],
    ],
    voice: [
      ["enable", "Turn on Yogurt Voice", "enable dictation"],
      ["shortcut", "Shortcut", "keyboard hotkey dictate push to talk"],
      ["voice-mic", "Microphone", "input device dictation"],
      ["permissions", "Permissions", "accessibility microphone"],
      ["voice-stt", "Transcription", "dictation stt deepgram local model"],
      ["cleanup", "Cleanup", "clean up provider model"],
      ["history", "History", "retention keep delete all dictations"],
    ],
    general: [
      ["appearance", "Appearance", "theme light dark mode system"],
      ["port", "Port", "server localhost"],
      ["browser", "Open browser on start", "launch startup"],
      ["detect", "Offer to record meetings", "meeting detection detected"],
      ["focus", "Bring app to front", "focus meeting detection detected"],
      ["stop", "Stop recording automatically", "auto stop meeting ends"],
      ["bubble", "Meeting bubble", "timer show recording overlay"],
      ["notifications", "System notifications", "alerts", "Notification" in window],
    ],
  };
  const search = query.toLowerCase();
  const terms = search.split(/\s+/);
  function rank(label: string) {
    const name = label.toLowerCase();
    return name === search ? 0 : name.startsWith(search) ? 1 : 2;
  }
  return sections.flatMap(({ id, label: section }) => {
    const entries: Entry[] = [["", section, sectionAliases[id]], ...(rows[id] ?? [])];
    return entries.flatMap(([target, label, aliases = "", available = true]) => {
      const text = `${section} ${label} ${aliases}`.toLowerCase();
      return available && terms.every((term) => text.includes(term))
        ? [{ id, section, label, target }]
        : [];
    });
  }).sort((a, b) => rank(a.label) - rank(b.label));
}
