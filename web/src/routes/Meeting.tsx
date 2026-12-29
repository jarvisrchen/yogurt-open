import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link, useLocation, useNavigate, useParams } from "react-router";
import { useTransitionTouches } from "../lib/viewTransition";
import { YogurtEditor } from "../editor";
import { TranscriptDock, type DockView } from "../components/TranscriptDock";
import { AskExperience } from "../components/AskExperience";
import { MicDevicePicker } from "../components/MicDevicePicker";
import { MicMuteToggle } from "../components/MicMuteToggle";
import { BubbleToggle } from "../components/BubbleToggle";
import { RefreshDevicesButton } from "../components/RefreshDevicesButton";
import { PauseToggle } from "../components/PauseToggle";
import { Button, buttonClassName } from "../components/Button";
import { CopyUrlButton } from "../components/CopyUrlButton";
import { SilenceStopBanner } from "../components/SilenceStopBanner";
import { MeetingLabels } from "../components/labels/MeetingLabels";
import { MeetingMetaPills, providerModelId } from "../components/MeetingMetaPills";
import { InlineTitle } from "../components/library/InlineTitle";
import { LABEL } from "../components/settings/labelClass";
import { bearerFetch, ensureSessionToken } from "../lib/session";
import {
  activeRecordingKey,
  detectedMeetingKey,
  meetingKey,
  meetingsApi,
  useActiveRecording,
  useMeeting,
  type Meeting as MeetingRecord,
} from "../lib/api/meetings";
import { useSettings } from "../lib/api/settings";
import { useLibraryBack } from "../components/library/libraryReturn";
import { useQueryClient } from "@tanstack/react-query";
import {
  storedSegmentToEvent,
  useSttError,
  type StoredTranscriptSegment,
  type TranscriptEvent,
} from "../lib/ws";
import { Slot, slots } from "../slots";
import { HttpError } from "../lib/httpError";
import { DELETED_ELSEWHERE, usePulledMeeting } from "../lib/pulledMeeting";

const LINE = "var(--color-line)";
const STRAW_SOFT = "var(--color-strsoft)";
const STRAW = "var(--color-straw)";

const NOTES_PLACEHOLDER =
  "Take sparse notes during the meeting. AI enhances them on End.";

interface MeetingCreatedResponse {
  id: string;
  title?: string;
}

interface ServerError {
  error?: string;
}

/** Keyed, so nothing of one meeting is shown in or saved to the next. */
export function Meeting() {
  const { id } = useParams<{ id: string }>();
  return <MeetingPage key={id} />;
}

function MeetingPage() {
  const params = useParams<{ id: string }>();
  const location = useLocation();
  const navigate = useNavigate();
  const libraryBack = useLibraryBack();

  // `id` is either the routed UUID, or `"new"` (the bootstrap shape).
  //
  // `/meeting/new` is its own route entry with no `:id` segment, so
  // `params.id` is undefined there and the pathname is the only thing
  // that identifies the bootstrap shape. Reading it off `params` alone
  // left `/meeting/new` inert: the bootstrap effect below never fired,
  // and a direct visit sat on an empty "New meeting" page forever.
  const routeId =
    params.id ?? (location.pathname === "/meeting/new" ? "new" : null);
  const meetingId = routeId === "new" ? null : routeId;
  const [recording, setRecording] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [errorIsStartFailure, setErrorIsStartFailure] = useState(false);
  const [token, setToken] = useState<string | null>(null);
  const [enhancing, setEnhancing] = useState(false);
  const [notesMd, setNotesMd] = useState<string>("");
  // A swap through `enrichedMarkdown` does not fire onChange, so it never triggers autosave.
  const [hydratedNotes, setHydratedNotes] = useState<{ md?: string; revision: number }>({ revision: 0 });

  const sttError = useSttError(meetingId, token);

  function setErrorMessage(message: string | null, isStartFailure = false) {
    setError(message);
    setErrorIsStartFailure(isStartFailure);
  }

  // Until this row has loaded, anything typed or saved here would replace notes the page never showed.
  const meetingQuery = useMeeting(meetingId ?? undefined);
  const meetingRow = meetingQuery.data;
  const queryClient = useQueryClient();
  // The LLM pill in the live header: until enhance runs there is no
  // `llm_model` stamp, so fall back to the active provider's model - the
  // one that *will* fuse these notes - the same way the STT pill falls
  // back to the active-recording poll before the row is refetched.
  const settings = useSettings().data;
  const activeProvider = settings?.providers.find((p) => p.is_active);
  const activeLlmModel = activeProvider && providerModelId(activeProvider);
  const liveRecap = settings?.general?.live_recap ?? false;
  const recapInMain = settings?.general?.live_recap_placement === "main";
  // Read at End, so the post page can reopen the dock on Recap.
  const dockOpenRef = useRef(false);
  const dockViewRef = useRef<DockView>("transcript");
  const notesLoaded = meetingRow !== undefined;
  // Unlike `isError`, the count holds through a retry, so the message does not blink.
  const loadFailed = !notesLoaded && meetingQuery.errorUpdateCount > 0;

  // Live-dock-loses-history-on-remount fix: parse the meeting row's
  // persisted `transcript_json` the same way MeetingPost's static dock
  // does (NOTES-09), map it onto live `TranscriptEvent`s via
  // `storedSegmentToEvent`, and hand it to TranscriptDock as a live-mode
  // seed — see that component's `history` prop doc. Navigating away from
  // a live meeting and back otherwise showed an empty dock that only
  // filled with new lines, even though the full transcript was already
  // persisted server-side.
  const transcriptHistory = useMemo<TranscriptEvent[]>(() => {
    const raw = meetingRow?.transcript_json;
    if (!raw) return [];
    try {
      const parsed: unknown = JSON.parse(raw);
      if (!Array.isArray(parsed)) return [];
      return parsed
        .filter(
          (s): s is StoredTranscriptSegment =>
            s !== null &&
            typeof s === "object" &&
            typeof s.ts_ms === "number" &&
            (s.channel === "me" || s.channel === "them") &&
            typeof s.text === "string",
        )
        .map(storedSegmentToEvent);
    } catch {
      return [];
    }
  }, [meetingRow?.transcript_json]);

  // Resync `recording` when landing/returning on a meeting that's already
  // live server-side (recording continues across navigation/reload/back —
  // the server `Registry` owns it, not this component). This only flips
  // local UI state to match reality; it must NEVER call startRecording()
  // (no POST /start) — that would 400 "already started" and paint a
  // spurious error banner for a meeting that's already recording fine.
  const activeRecording = useActiveRecording();
  const paused =
    recording &&
    activeRecording.data?.id === meetingId &&
    activeRecording.data.paused_since != null;
  useEffect(() => {
    if (meetingId && activeRecording.data?.id === meetingId) {
      setRecording(true);
    }
  }, [meetingId, activeRecording.data]);

  // The server can end a recording on its own (window closed, silence).
  // `sawActiveRef` keeps a stale poll that predates the start from reading
  // as a stop, and `stoppingRef` keeps a manual End from also triggering this.
  const sawActiveRef = useRef<string | null>(null);
  const stoppingRef = useRef(false);
  useEffect(() => {
    if (!meetingId || activeRecording.data === undefined) return;
    if (activeRecording.data?.id === meetingId) {
      sawActiveRef.current = meetingId;
      return;
    }
    if (sawActiveRef.current === meetingId && recording && !stoppingRef.current) {
      sawActiveRef.current = null;
      void endMeeting(true);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [meetingId, activeRecording.data, recording]);

  const title = meetingId
    ? (meetingRow?.title ?? "Untitled meeting")
    : "New meeting";

  // Always-latest refs so the unmount-flush effect (which only runs its
  // cleanup once, at true unmount) and `flushNotes` never read a stale
  // closure. Plain assignment during render is the standard React pattern
  // for this — no separate effect needed.
  const meetingIdRef = useRef(meetingId);
  meetingIdRef.current = meetingId;
  const notesMdRef = useRef(notesMd);
  notesMdRef.current = notesMd;
  const lastSavedNotesRef = useRef<string>("");

  // A row can be older than what was typed and saved here, so it fills the editor only until the first keystroke.
  const notesEditedRef = useRef(false);
  useEffect(() => {
    if (notesEditedRef.current || !meetingRow) return;
    const notes = meetingRow.notes_md ?? "";
    if (notes === lastSavedNotesRef.current) return;
    setHydratedNotes((was) => ({ md: notes, revision: was.revision + 1 }));
    // That swap skips onChange, and End meeting or an unmount before the next render would otherwise save empty notes.
    notesMdRef.current = notes;
    setNotesMd(notes);
    lastSavedNotesRef.current = notes;
  }, [meetingRow]);
  const handleNotesChange = useCallback((markdown: string) => {
    notesEditedRef.current = true;
    notesMdRef.current = markdown;
    setNotesMd(markdown);
  }, []);

  const [deletedElsewhere, setDeletedElsewhere] = useState(false);
  usePulledMeeting(meetingId, (change) => {
    if (change !== "unknown") setDeletedElsewhere(change === "deleted");
    else
      void meetingQuery.refetch().then(({ error, isSuccess, isFetching }) => {
        if (error instanceof HttpError && error.status === 404) setDeletedElsewhere(true);
        // Still fetching means a newer change took over.
        else if (isSuccess && !isFetching) setDeletedElsewhere(false);
      });
    // Everything typed here is saved, so the refetched row may fill the editor again.
    if (notesMdRef.current === lastSavedNotesRef.current) notesEditedRef.current = false;
  });

  const flushNotes = useCallback(async () => {
    const id = meetingIdRef.current;
    if (!id) return true;
    const md = notesMdRef.current;
    if (md === lastSavedNotesRef.current) return true;
    try {
      await meetingsApi.patch(id, { notes_md: md });
      lastSavedNotesRef.current = md;
      // A quick return to this meeting fills the editor from the cached row.
      queryClient.setQueryData<MeetingRecord>(meetingKey(id), (row) => row && { ...row, notes_md: md });
      return true;
    } catch {
      // Best-effort — a later autosave tick or the End-meeting flush
      // retries. Notes still live in the editor either way; nothing is
      // silently lost, just not yet durable server-side.
      return false;
    }
  }, [queryClient]);

  useEffect(() => {
    if (!meetingId || !notesLoaded) return;
    const t = setTimeout(() => {
      void flushNotes();
    }, 800);
    return () => clearTimeout(t);
  }, [notesMd, meetingId, notesLoaded, flushNotes]);

  useEffect(() => {
    return () => {
      void flushNotes();
    };
  }, [flushNotes]);

  useEffect(() => {
    let cancelled = false;
    ensureSessionToken().then(
      (t) => {
        if (!cancelled) setToken(t);
      },
      (e: unknown) => {
        if (!cancelled) {
          setErrorMessage(
            e instanceof Error
              ? `Failed to load session token: ${e.message}`
              : "Failed to load session token",
          );
        }
      },
    );
    return () => {
      cancelled = true;
    };
  }, []);

  // Guards the auto-start-on-mount call (below) against StrictMode's
  // dev-only double-invoke of effects — a second POST /start on an
  // already-started meeting would 400 ("meeting already started") and
  // paint a spurious error the user never caused.
  const autoStartedRef = useRef(false);

  // Lets `endMeeting` skip its post-await state updates once the
  // successful-navigate branch has already unmounted this component.
  const isMountedRef = useRef(true);
  useEffect(() => {
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  async function startRecording() {
    const id = meetingId;
    if (!id) return;
    setErrorMessage(null);
    try {
      const res = await bearerFetch(`/api/meetings/${id}/start`, { method: "POST" });
      if (!res.ok) {
        const body = (await res.json().catch(() => ({}))) as ServerError;
        setErrorMessage(
          body.error ?? `Failed to start recording (${res.status})`,
          true,
        );
        return;
      }
      sawActiveRef.current = null;
      setRecording(true);
      // /start stamps started_at + stt_engine on the row; refetch so the
      // meta pills reflect the real engine instead of the poll fallback.
      void queryClient.invalidateQueries({ queryKey: meetingKey(id) });
      // Both are 5s-polled; don't leave the detection banner up while recording.
      void queryClient.invalidateQueries({ queryKey: detectedMeetingKey });
      void queryClient.invalidateQueries({ queryKey: activeRecordingKey });
    } catch (e) {
      setErrorMessage(
        e instanceof Error ? e.message : "Failed to start recording",
        true,
      );
    }
  }

  /** False when the stop failed, with the error already shown. */
  async function stopRecording(): Promise<boolean> {
    if (!meetingId) return false;
    setErrorMessage(null);
    stoppingRef.current = true;
    try {
      const res = await bearerFetch(`/api/meetings/${meetingId}/stop`, { method: "POST" });
      if (!res.ok) {
        const body = (await res.json().catch(() => ({}))) as ServerError;
        setErrorMessage(body.error ?? `Failed to stop recording (${res.status})`);
        stoppingRef.current = false;
        return false;
      }
      sawActiveRef.current = null;
      setRecording(false);
      // Clear the active-recording cache HERE, not just on the next poll.
      // `MeetingPost` bounces back to this route while that cached value
      // still names this meeting, and `useActiveRecording` only refetches
      // every 5 s — so `endMeeting`'s navigate would land on /post and be
      // redirected straight back, reading as a dead "End meeting" click.
      // `setQueryData` rather than `invalidateQueries`: an invalidation
      // still races the in-flight refetch that caused the staleness.
      queryClient.setQueryData(activeRecordingKey, null);
      void queryClient.invalidateQueries({ queryKey: meetingKey(meetingId) });
      return true;
    } catch (e) {
      stoppingRef.current = false;
      setErrorMessage(e instanceof Error ? e.message : "Failed to stop recording");
      return false;
    }
  }

  // /meeting/new bootstrap: as soon as we have a token, POST /api/meetings,
  // then replace-navigate to /meeting/:id, which starts the recording.
  // Replace (not push) so the back button doesn't return to the bootstrap URL.
  useEffect(() => {
    if (routeId !== "new") return;
    if (!token) return;
    let cancelled = false;
    (async () => {
      try {
        const res = await bearerFetch("/api/meetings", { method: "POST" });
        if (!res.ok) {
          const body = (await res.json().catch(() => ({}))) as ServerError;
          if (!cancelled) {
            setErrorMessage(
              body.error ?? `Failed to create meeting (${res.status})`,
            );
          }
          return;
        }
        const json = (await res.json()) as MeetingCreatedResponse;
        if (!cancelled) {
          navigate(`/meeting/${json.id}`, { replace: true, state: { autoStart: true } });
        }
      } catch (e) {
        if (!cancelled) {
          setErrorMessage(
            e instanceof Error ? e.message : "Failed to create meeting",
          );
        }
      }
    })();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [routeId, token, navigate]);

  // Task NOTES-01, the actual production path: the Library sidebar's
  // "+ New meeting" button (and its ⌘N twin) already POST /api/meetings
  // themselves via `useCreateMeeting`, then `navigate(/meeting/:id)`
  // directly with a REAL id — they never hit the `/meeting/new` bootstrap
  // route above (that route has no `:id` segment, so `routeId` is never
  // literally `"new"` when reached that way; it's kept only for direct
  // URL bootstrapping). Sidebar.tsx / Library.tsx thread
  // `{ state: { autoStart: true } }` through that navigation so this
  // effect knows to fire /start immediately, same one-click-and-
  // recording contract, same `autoStartedRef` StrictMode guard.
  const [autoStartRequested] = useState(
    (location.state as { autoStart?: boolean } | null)?.autoStart === true,
  );
  const arriving = useTransitionTouches("/meeting/:id");
  const recordMorph = arriving && autoStartRequested ? { viewTransitionName: "record-control" } : undefined;
  useEffect(() => {
    if (!autoStartRequested) return;
    if (!meetingId || !token) return;
    if (autoStartedRef.current) return;
    autoStartedRef.current = true;
    // The history entry keeps its state through a reload and Back, which must not record again.
    navigate(".", { replace: true, state: null });
    void startRecording();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [autoStartRequested, meetingId, token]);

  // End meeting: stop any active recording (so the server's transcript
  // accumulator has flushed before enhance reads it), flush notes, then
  // navigate straight to the post-meeting view with the raw notes carried
  // in router state under `autoEnhance` - MeetingPost fires the enhance
  // POST itself (task 2, "start streaming immediately on End meeting") so
  // the user sees the streamed preview instead of staring at a busy button
  // for the whole round-trip.
  async function endMeeting(serverStopped = false) {
    if (!meetingId || !token) return;
    setErrorMessage(null);
    setEnhancing(true);
    try {
      // A failed stop stays here with its error: the post page would bounce
      // straight back while the recording is still active. Once the server has
      // already ended it there is nothing to stop, and after a server restart
      // the stop answers "meeting not found".
      if (recording && !serverStopped && !(await stopRecording())) {
        setEnhancing(false);
        return;
      }
      // Enhance never saves notes over the row, so text that did not save here would be gone after End.
      if (!(await flushNotes())) {
        setErrorMessage("Your notes did not save. Try End meeting again.");
        setEnhancing(false);
        return;
      }
      navigate(`/meeting/${meetingId}/post`, {
        state: {
          // Enhance works from the notes it is given, so unloaded ones wait for the post page's own button.
          autoEnhance: meetingRow && { notes_md: notesMd, title: meetingRow.title },
          dockRecap: !recapInMain && dockOpenRef.current && dockViewRef.current === "recap",
        },
      });
      // Successful navigation unmounts this component — don't touch state
      // afterward (React warns on unmounted-component updates, and there's
      // no UI left to reflect it anyway).
      return;
    } catch (e) {
      if (isMountedRef.current) {
        setErrorMessage(e instanceof Error ? e.message : "Failed to end meeting");
      }
    }
    if (isMountedRef.current) setEnhancing(false);
  }

  return (
    <div
      className="min-h-screen dock-gutter"
      style={{ backgroundColor: "var(--color-paper)" }}
    >
      <main className="max-w-165 mx-auto px-10 py-12 space-y-6">
        <Link
          {...libraryBack}
          className="inline-flex items-center gap-1.5 text-ui font-medium text-mut hover:text-ink transition-colors"
          aria-label="Back to library — recording continues in the background"
          title={
            recording
              ? "Back to library — recording continues in the background"
              : "Back to library"
          }
        >
          <span aria-hidden>←</span>
          <span>Library</span>
          {recording && (
            <span
              aria-hidden
              className={`inline-block w-1.5 h-1.5 rounded-full ml-1 ${paused ? "bg-mut" : "bg-[var(--color-straw)] animate-recpulse"}`}
              title={paused ? "paused" : "recording"}
            />
          )}
        </Link>
        <header className="space-y-2 dock-visible">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-center gap-3 min-w-0">
              {meetingId ? (
                <InlineTitle
                  id={meetingId}
                  title={title}
                  startedAt={meetingRow?.started_at}
                  className="heading-title"
                  viewTransitionName={arriving ? "meeting-title" : undefined}
                />
              ) : (
                <h1 className="heading-title">
                  {title}
                </h1>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {meetingId && <CopyUrlButton />}
              {meetingId &&
                recording &&
                activeRecording.data?.id === meetingId &&
                activeRecording.data.bubble_hidden != null && (
                  <BubbleToggle
                    meetingId={meetingId}
                    hidden={activeRecording.data.bubble_hidden}
                    onError={(m) => setErrorMessage(m)}
                  />
                )}
              {meetingId && !recording && (
                <button
                  type="button"
                  onClick={() => startRecording()}
                  className={buttonClassName("primary")}
                  style={recordMorph}
                >
                  Start recording
                </button>
              )}
              {meetingId && recording && (
                <PauseToggle
                  meetingId={meetingId}
                  paused={paused}
                  onError={(m) => setErrorMessage(m)}
                  style={recordMorph}
                />
              )}
              {meetingId && (
                <button
                  type="button"
                  onClick={() => endMeeting()}
                  disabled={enhancing}
                  aria-busy={enhancing}
                  data-testid="end-meeting"
                  className={buttonClassName("primary")}
                >
                  {enhancing ? "Enhancing…" : "End meeting"}
                </button>
              )}
            </div>
          </div>
          {meetingId && (
            <MeetingMetaPills
              startedAt={meetingRow?.started_at}
              endedAt={meetingRow?.ended_at}
              sttEngine={
                meetingRow?.stt_engine ??
                (recording ? activeRecording.data?.stt ?? null : null)
              }
              llmModel={meetingRow?.llm_model ?? activeLlmModel}
              llmPending={!meetingRow?.llm_model}
              llmLocked={enhancing}
            />
          )}
          {meetingId && <MeetingLabels meetingId={meetingId} />}
          {meetingId && (
            <div className="flex flex-col sm:flex-row gap-x-4 gap-y-2">
              <div className="flex-1 min-w-0 space-y-1.5">
                <div className="flex items-center h-5">
                  <label className={LABEL}>Microphone</label>
                  <RefreshDevicesButton className="ml-auto" />
                </div>
                <MicDevicePicker meetingId={meetingId} recording={recording} />
                <MicMuteToggle meetingId={meetingId} recording={recording} />
              </div>
              <Slot of={slots.meetingAudio} meetingId={meetingId} recording={recording} />
            </div>
          )}
          {meetingId && (
            <Slot of={slots.meetingAttachments} key={meetingId} meetingId={meetingId}
              recording={recording && !paused && !enhancing} active={activeRecording.data} />
          )}
        </header>

        {recording &&
          meetingId &&
          activeRecording.data?.id === meetingId &&
          activeRecording.data.auto_stop_at != null && (
            <SilenceStopBanner
              meetingId={meetingId}
              autoStopAt={activeRecording.data.auto_stop_at}
            />
          )}

        {deletedElsewhere && (
          <div role="alert" className="rounded-card border border-straw bg-strsoft px-4 py-3 text-ui text-straw">
            {DELETED_ELSEWHERE}
          </div>
        )}

        {loadFailed && !deletedElsewhere && (
          <div
            role="alert"
            className="rounded-card border border-straw bg-strsoft px-4 py-3 text-ui text-straw flex items-center justify-between gap-3"
          >
            <span>
              Could not load the notes, so you cannot edit them yet.
              {recording && !paused && " The recording continues."}
            </span>
            <Button
              variant="secondary"
              size="sm"
              disabled={meetingQuery.isFetching}
              onClick={() => void meetingQuery.refetch()}
            >
              Retry
            </Button>
          </div>
        )}

        {error && (
          <div
            role="alert"
            className="rounded-card px-4 py-3 text-ui space-y-1.5"
            style={{
              backgroundColor: STRAW_SOFT,
              color: STRAW,
              border: `1px solid ${STRAW}`,
            }}
          >
            <p>{error}</p>
            {errorIsStartFailure &&
              (/screen recording|declined tccs/i.test(error) ? (
                <p className="space-y-1.5">
                  Grant Screen &amp; System Audio Recording to the app that
                  launched yogurt (your terminal, or Homebrew), then quit and
                  reopen it. A recently changed grant only takes effect on the
                  next launch.{" "}
                  <a
                    href="x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
                    className="inline-block underline font-semibold hover:opacity-80"
                  >
                    Open macOS Screen Recording settings
                  </a>
                </p>
              ) : (
                <Link
                  to="/settings"
                  className="inline-block underline font-semibold hover:opacity-80"
                >
                  Open Settings
                </Link>
              ))}
          </div>
        )}

        {sttError.message && (
          <div
            role="alert"
            data-testid="stt-error-banner"
            className="rounded-button px-4 py-3 text-ui font-semibold bg-strsoft text-ink border border-straw/40 flex items-center justify-between gap-3"
          >
            <span>{sttError.message}</span>
            <button
              type="button"
              onClick={sttError.dismiss}
              aria-label="Dismiss notice"
              className="shrink-0 text-mut hover:text-ink"
            >
              ✕
            </button>
          </div>
        )}

        <Slot of={slots.meetingLive} meetingId={meetingId} token={token} meeting={meetingRow} recording={recording} />

        <section
          className="rounded-card bg-card p-6"
          style={{ border: `1px solid ${LINE}` }}
        >
          <YogurtEditor
            initialMarkdown=""
            enrichedMarkdown={hydratedNotes.md}
            enrichedRevision={hydratedNotes.revision}
            placeholder={NOTES_PLACEHOLDER}
            editable={notesLoaded && !deletedElsewhere}
            onChange={handleNotesChange}
          />
        </section>
      </main>

      <TranscriptDock
        meetingId={meetingId}
        token={token}
        history={transcriptHistory}
        recap={liveRecap && !recapInMain ? (recording ? "recording" : "stopped") : undefined}
        onOpenChange={(open) => {
          dockOpenRef.current = open;
        }}
        onViewChange={(view) => {
          dockViewRef.current = view;
        }}
      />

      {/* Phase 6 (Plan 06-02): floating Ask-pill / chat window. Mounted at
          the route root (sibling to TranscriptDock) so the fixed-position
          pill never reflows under the notes column and persists across
          editor remounts. */}
      <AskExperience meetingId={meetingId} token={token} />
    </div>
  );
}
