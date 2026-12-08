import { useEffect, useState } from "react";
import { Check, Link2, X } from "lucide-react";

interface Props {
  /** Defaults to the current page. */
  url?: string;
  /** Replaces the page header's padding and hover classes, which a library row sets differently. */
  className?: string;
  /** The color while idle, which a library row keeps quieter until the row is hovered. */
  idleTone?: string;
}

export function CopyUrlButton({
  url,
  className = "p-1.5 not-data-result:hover:bg-line/40",
  idleTone = "text-mut hover:text-ink",
}: Props) {
  const [result, setResult] = useState<"copied" | "failed" | null>(null);

  // Revert in an effect, not the click handler, so unmounting mid-flight (End meeting navigates away) clears the timer.
  useEffect(() => {
    if (!result) return;
    const t = setTimeout(() => setResult(null), 1500);
    return () => clearTimeout(t);
  }, [result]);

  const onClick = async (e: React.MouseEvent) => {
    // Inside a library row's link, the click would otherwise open the meeting.
    e.preventDefault();
    try {
      await navigator.clipboard.writeText(url ?? window.location.href);
      setResult("copied");
    } catch (err) {
      console.error("copy meeting URL failed", err);
      setResult("failed");
    }
  };

  const label = result === "failed" ? "Couldn't copy meeting URL" : "Copy meeting URL";
  return (
    <>
      <button
        type="button"
        aria-label={label}
        title={label}
        onClick={onClick}
        data-result={result ?? undefined}
        className={`shrink-0 rounded-button focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue/40 ${
          result === "copied" ? "text-matcha" : result === "failed" ? "text-straw" : idleTone
        } ${className}`}
      >
        {result === "copied" ? (
          <Check size={16} aria-hidden />
        ) : result === "failed" ? (
          <X size={16} aria-hidden />
        ) : (
          <Link2 size={16} aria-hidden />
        )}
      </button>
      {/* A sibling, since a button's children are presentational and a live region inside one may never be announced. */}
      <span role="status" className="sr-only">
        {result === "copied" ? "Copied" : result === "failed" ? "Couldn't copy" : ""}
      </span>
    </>
  );
}
