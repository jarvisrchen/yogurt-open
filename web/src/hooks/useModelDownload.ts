// The in-flight model download lives in this module, not in a component, so leaving Settings
// does not drop it. One app-wide `/ws` subscription in the Shell feeds it.
// Only one download is tracked: frames for another model are ignored while one is shown,
// and adopted when none is, so a download started elsewhere (another tab, `yogurt ctl`) still shows.
import { useCallback, useEffect, useSyncExternalStore } from "react";
import { useQueryClient } from "@tanstack/react-query";
import {
  cancelDownload,
  fetchModel,
  startDownload,
  sttKeys,
} from "../lib/api/stt";
import { ensureSessionToken } from "../lib/session";
import { flashTitle, reportFocus } from "../lib/pageFocus";
import { importApi } from "../lib/api/granolaImport";
import { applyImportEvent, applyImportStatus, type ImportEvent } from "./useGranolaImport";
import { voiceKey, voiceTryKey } from "../lib/api/voice";
import { UPDATE_KEY, type UpdateStatus } from "../lib/api/update";
import { slots } from "../slots";
import { labelsKey } from "../lib/api/labels";
import { activeRecordingKey, meetingsKey } from "../lib/api/meetings";
import { settingsKey } from "../lib/api/settings";
import { hasPro, LICENSE_KEY, proOf, today, useLicense, type License } from "../lib/entitlements";
import { useDayNow } from "../components/voice/useDayNow";

import type { DownloadState } from "../components/settings/modelTypes";
export type { DownloadState } from "../components/settings/modelTypes";

export interface ModelDownload {
  model: string;
  progress: DownloadState;
  dialogOpen: boolean;
}

export type DownloadEvent =
  | {
      type: "stt_model_download_progress";
      model: string;
      bytes_downloaded: number;
      total_bytes: number;
      bytes_per_sec: number;
      eta_seconds: number | null;
    }
  | { type: "stt_model_download_complete"; model: string }
  | { type: "stt_model_download_error"; model: string; error: string }
  | { type: "stt_model_download_cancelled"; model: string };

const INITIAL: DownloadState = {
  bytesDownloaded: 0,
  totalBytes: 0,
  bytesPerSec: 0,
  etaSeconds: null,
  complete: false,
  error: null,
};

export const READY_MS = 3000;
const RECONNECT_MS = 2000;

let current: ModelDownload | null = null;
const listeners = new Set<() => void>();

function set(next: ModelDownload | null) {
  current = next;
  listeners.forEach((l) => l());
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

export function useModelDownload(): ModelDownload | null {
  return useSyncExternalStore(subscribe, () => current);
}

function withProgress(patch: Partial<DownloadState>) {
  if (current) set({ ...current, progress: { ...current.progress, ...patch } });
}

export async function beginDownload(model: string): Promise<void> {
  set({ model, progress: INITIAL, dialogOpen: true });
  try {
    await startDownload(model);
  } catch (e) {
    // 409: the server already runs this download, so its frames will fill in the progress.
    const msg = e instanceof Error ? e.message : String(e);
    if (!msg.startsWith("409") && current?.model === model) {
      withProgress({ error: msg });
    }
  }
}

export function showDownloadDialog() {
  if (current) set({ ...current, dialogOpen: true });
}

/** Closing on an error dismisses the failed download. A running one keeps going in the background. */
export function hideDownloadDialog() {
  if (!current) return;
  set(current.progress.error ? null : { ...current, dialogOpen: false });
}

export async function cancelActiveDownload(): Promise<void> {
  if (!current) return;
  const { model } = current;
  set(null);
  try {
    await cancelDownload(model);
  } catch {
    // 409: it finished or failed first, and that frame arrives on its own.
  }
}

export function dismissDownload() {
  set(null);
}

export function applyDownloadEvent(ev: DownloadEvent, onModelsChanged: () => void) {
  if (ev.type !== "stt_model_download_progress") onModelsChanged();
  if (current && current.model !== ev.model) return;
  if (ev.type === "stt_model_download_cancelled") {
    set(null);
    return;
  }
  if (!current) set({ model: ev.model, progress: INITIAL, dialogOpen: false });

  if (ev.type === "stt_model_download_progress") {
    withProgress({
      bytesDownloaded: ev.bytes_downloaded,
      totalBytes: ev.total_bytes,
      bytesPerSec: ev.bytes_per_sec,
      etaSeconds: ev.eta_seconds,
      error: null,
    });
  } else if (ev.type === "stt_model_download_complete") {
    withProgress({ complete: true, error: null });
    window.setTimeout(() => {
      if (current?.model === ev.model && current.progress.complete) set(null);
    }, READY_MS);
  } else {
    withProgress({ error: ev.error });
  }
}

/** A frame can be missed while the socket is down, and a server restart kills a download without one. Ask the server instead. */
async function reconcile() {
  if (!current || current.progress.complete || current.progress.error) return;
  const { model } = current;
  const m = await fetchModel(model);
  if (m.downloading || current?.model !== model) return;
  if (m.downloaded) withProgress({ complete: true });
  else withProgress({ error: "The download stopped before it finished." });
}

/** Mounted once, in the Shell. The Granola import, Voice history, and `appSocket` slot frames share its one socket. */
export function useModelDownloadEvents() {
  const qc = useQueryClient();
  const pro = proOf(useLicense().data);
  const expires = pro?.active && pro.expires;
  const day = useDayNow();

  const refreshLicense = useCallback(async (denied = false) => {
    const before = qc.getQueryData<License | null>(LICENSE_KEY);
    if (denied && !hasPro(before)) return;
    // Invalidation alone reuses an in-flight first request, which can predate the license change.
    void qc.cancelQueries({ queryKey: LICENSE_KEY, exact: true });
    await qc.invalidateQueries({ queryKey: LICENSE_KEY });
    // Library and Voice can already show Pro data while the first license is pending.
    const changed = before === undefined || hasPro(before) !== hasPro(qc.getQueryData(LICENSE_KEY));
    if (denied && !changed) return;
    const keys = changed ? [meetingsKey, labelsKey, voiceKey, settingsKey] : [activeRecordingKey, settingsKey];
    for (const queryKey of keys) {
      void qc.cancelQueries({ queryKey });
      void qc.invalidateQueries({ queryKey });
    }
  }, [qc]);

  useEffect(() => {
    if (!expires) return;
    const check = () => {
      if (today() > expires) void refreshLicense();
    };
    check();
    window.addEventListener("focus", check);
    return () => window.removeEventListener("focus", check);
  }, [day, expires, refreshLicense]);

  useEffect(() => {
    let cancelled = false;
    let ws: WebSocket | null = null;
    let retry: number | undefined;
    let stopFocus: (() => void) | undefined;
    const onModelsChanged = () =>
      qc.invalidateQueries({ queryKey: sttKeys.models });

    const onProRequired = () => void refreshLicense(true);
    window.addEventListener("yogurt:pro-required", onProRequired);

    const connect = async (isReconnect: boolean) => {
      let token: string;
      try {
        token = await ensureSessionToken();
      } catch {
        if (!cancelled) retry = window.setTimeout(() => connect(true), RECONNECT_MS);
        return;
      }
      if (cancelled) return;

      const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
      ws = new WebSocket(
        `${proto}//${window.location.host}/ws?token=${encodeURIComponent(token)}`,
      );
      const socket = ws;
      ws.onopen = async () => {
        stopFocus?.();
        stopFocus = reportFocus(socket);
        importApi.status().then(applyImportStatus, () => {});
        if (isReconnect) {
          onModelsChanged();
          reconcile().catch(() => {});
          await refreshLicense();
          if (cancelled || ws !== socket) return;
        }
        slots.appSocket.forEach((l) => l.open(qc, isReconnect));
      };
      ws.onmessage = (event) => {
        let frame: unknown;
        try {
          frame = JSON.parse(event.data as string);
        } catch {
          return;
        }
        const type = String((frame as { type?: unknown } | null)?.type);
        if (type.startsWith("stt_model_download_")) {
          applyDownloadEvent(frame as DownloadEvent, onModelsChanged);
        } else if (type.startsWith("import_")) {
          applyImportEvent(frame as ImportEvent);
        } else if (type === "update_status") {
          // A poll already in flight holds an older status, and would move the bar backwards when it lands.
          void qc.cancelQueries({ queryKey: UPDATE_KEY });
          qc.setQueryData(UPDATE_KEY, (frame as { status: UpdateStatus }).status);
        } else if (type === "license_changed") {
          void refreshLicense();
        } else if (type === "dictation_saved") {
          qc.invalidateQueries({ queryKey: voiceKey });
        } else if (type === "voice_try") {
          qc.setQueryData(voiceTryKey, frame);
        } else if (type === "bubble_return") {
          flashTitle();
        }
        slots.appSocket.forEach((l) => l.frame(type, frame, qc));
      };
      ws.onclose = () => {
        if (!cancelled) retry = window.setTimeout(() => connect(true), RECONNECT_MS);
      };
    };
    connect(false);

    return () => {
      cancelled = true;
      window.clearTimeout(retry);
      window.removeEventListener("yogurt:pro-required", onProRequired);
      stopFocus?.();
      if (ws) {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onclose = null;
        if (
          ws.readyState === WebSocket.CONNECTING ||
          ws.readyState === WebSocket.OPEN
        ) {
          ws.close();
        }
      }
    };
  }, [qc, refreshLicense]);
}
