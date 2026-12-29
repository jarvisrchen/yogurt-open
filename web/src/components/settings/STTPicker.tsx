// The Cloud card is Deepgram only because the server supports no other cloud STT.
import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { settingsApi, type General } from "../../lib/api/settings";
import { LocalSTTCard } from "./LocalSTTCard";
import { RECOMMENDED_MODEL } from "./modelTypes";
import { TestKeyButton } from "./TestKeyButton";
import { Button } from "../Button";
import { fieldClassName, SECRET_FIELD } from "../field";
import { Pill } from "../Pill";
import { LABEL } from "./labelClass";

// http() throws "<status> <statusText>: <body>". The 422 body is {"error": "<msg>"},
// so show just the message and fall back to the raw text for any other shape.
export function patchErrorMessage(err: unknown): string {
  const raw = err instanceof Error ? err.message : String(err);
  const jsonStart = raw.indexOf("{");
  if (jsonStart === -1) return raw;
  try {
    const parsed = JSON.parse(raw.slice(jsonStart)) as { error?: string };
    return parsed.error ?? raw;
  } catch {
    return raw;
  }
}

export function STTPicker() {
  const qc = useQueryClient();
  const q = useQuery({ queryKey: ["settings"], queryFn: settingsApi.get });
  const patch = useMutation({
    mutationFn: (p: Partial<General>) => settingsApi.patch(p),
    onSuccess: () => qc.invalidateQueries({ queryKey: ["settings"] }),
  });
  const [keyDraft, setKeyDraft] = useState("");
  const setSttKey = useMutation({
    mutationFn: (k: string) => settingsApi.setSttKey(k),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ["settings"] });
      setKeyDraft("");
    },
  });

  if (q.isLoading || !q.data) {
    return (
      <p className="text-ui text-mut">Loading transcription…</p>
    );
  }
  const general = q.data.general;
  const isLocal = general.stt_provider === "local";
  const selectedModel = general.stt_model || RECOMMENDED_MODEL;

  return (
    <div className="space-y-3">
      {patch.isError && (
        <p data-testid="stt-patch-error" className="text-ui text-straw">
          {patchErrorMessage(patch.error)}
        </p>
      )}
      <p className="text-meta text-mut">
        Changes apply to the next recording.
      </p>
      <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
      <article id="setting-cloud"
        data-testid="cloud-stt-card"
        className={
          "rounded-card bg-card p-5 space-y-4 " +
          (!isLocal
            ? "border-[1.5px] border-blue shadow-button-blue"
            : "border border-line")
        }
      >
        <header className="flex items-center justify-between gap-3">
          <div className="flex items-center gap-2 min-w-0">
            <h3 className="heading-card truncate">Cloud</h3>
            <Pill tone="neutral">Deepgram</Pill>
          </div>
          {!isLocal ? (
            <Pill tone="matcha" className="shrink-0">
              <span
                className="inline-block w-1.75 h-1.75 rounded-pill bg-matcha"
                aria-hidden
              />
              In use
            </Pill>
          ) : (
            <Button
              variant="primary"
              className="px-3 py-1.5 whitespace-nowrap shrink-0"
              onClick={() => patch.mutate({ stt_provider: "cloud" })}
            >
              Use Cloud
            </Button>
          )}
        </header>
        <p className="text-meta text-mut">
          Real-time partials, ~2s end-to-end via Deepgram. Audio is sent to
          the provider.
        </p>

        <div id="setting-deepgram" className="border-t border-line pt-4 mt-4 space-y-2">
          <div className={LABEL}>
            Deepgram API key · stored locally
          </div>
          {q.data.deepgram_key_masked ? (
            <div className="flex items-center gap-2">
              <span className="text-ui text-ink">{q.data.deepgram_key_masked}</span>
              <span className="text-matcha text-meta font-medium">
                ✓ stored
              </span>
            </div>
          ) : (
            <div className="text-meta text-mut">No key stored yet.</div>
          )}
          {/* Keep the key alone in its own form: browsers take a formless password field's neighbours for a login and fill the Settings search box. */}
          <form
            className="flex flex-wrap items-center gap-2 pt-1"
            onSubmit={(e) => {
              e.preventDefault();
              if (keyDraft && !setSttKey.isPending) setSttKey.mutate(keyDraft);
            }}
          >
            <input
              type="password"
              {...SECRET_FIELD}
              placeholder="Paste key…"
              aria-label="Deepgram API key"
              className={fieldClassName("md", "flex-1 font-mono placeholder:font-sans")}
              value={keyDraft}
              onChange={(e) => setKeyDraft(e.target.value)}
            />
            <Button
              type="submit"
              variant="secondary"
              className="px-3 py-1.5"
              disabled={!keyDraft || setSttKey.isPending}
            >
              {setSttKey.isPending ? "Saving…" : "Save key"}
            </Button>
            <TestKeyButton
              providerName="Deepgram"
              draft={keyDraft}
              hasStoredKey={!!q.data.deepgram_key_masked}
              testFn={settingsApi.testSttKey}
            />
          </form>
        </div>
      </article>

      <LocalSTTCard
        active={isLocal}
        selectedModel={selectedModel}
        onSelectModel={(name) =>
          patch.mutate({ stt_provider: "local", stt_model: name })
        }
        onActivate={() =>
          patch.mutate({
            stt_provider: "local",
            stt_model: selectedModel,
          })
        }
      />
      </div>
    </div>
  );
}
