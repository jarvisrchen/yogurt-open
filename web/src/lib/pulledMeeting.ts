import { useEffect, useRef } from "react";

export interface Pulled {
  written: string[];
  deleted: string[];
}

const EVENT = "yogurt:cloud-pulled";

/** Tells the open meeting page what a Cloud download changed here. `null` means frames may have been missed, so any meeting may have changed. */
export function announcePulled(pulled: Pulled | null) {
  window.dispatchEvent(new CustomEvent<Pulled | null>(EVENT, { detail: pulled }));
}

export function usePulledMeeting(id: string | null, onPulled: (change: "written" | "deleted" | "unknown") => void) {
  const latest = useRef(onPulled);
  latest.current = onPulled;
  useEffect(() => {
    if (!id) return;
    const listen = (e: Event) => {
      const pulled = (e as CustomEvent<Pulled | null>).detail;
      if (!pulled) latest.current("unknown");
      else if (pulled.written.includes(id)) latest.current("written");
      else if (pulled.deleted.includes(id)) latest.current("deleted");
    };
    window.addEventListener(EVENT, listen);
    return () => window.removeEventListener(EVENT, listen);
  }, [id]);
}

export const DELETED_ELSEWHERE =
  "This meeting was deleted on another Mac. Copy anything you want to keep from this page. Earlier versions are in your Cloud's History.";
