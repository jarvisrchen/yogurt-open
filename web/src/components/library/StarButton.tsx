import { Star } from "lucide-react";
import { useToggleStarred } from "../../lib/api/meetings";

interface Props {
  id: string;
  starred: boolean;
  /** Replaces the page header's padding and hover classes, which a library row sets differently. */
  className?: string;
  /** The color while unstarred, which a library row keeps quieter until the row is hovered. */
  idleTone?: string;
  disabled?: boolean;
}

export function StarButton({
  id,
  starred,
  className = "p-1.5 hover:bg-line/40",
  idleTone = "text-mut hover:text-ink",
  disabled = false,
}: Props) {
  const star = useToggleStarred();
  const label = starred ? "Unstar meeting" : "Star meeting";
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={starred}
      onClick={(e) => {
        // Inside a library row's link, the click would otherwise open the meeting.
        e.preventDefault();
        e.stopPropagation();
        star.mutate({ id, starred: !starred });
      }}
      disabled={disabled || star.isPending}
      className={`shrink-0 rounded-button focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue/40 ${
        starred ? "text-straw" : idleTone
      } ${className}`}
    >
      <Star size={16} className={starred ? "fill-current" : undefined} aria-hidden />
    </button>
  );
}
