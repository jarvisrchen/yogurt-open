import { labelTone, type LabelColor } from "../../lib/labelColors";

interface Props {
  label: { name: string; color: LabelColor };
  size?: "sm" | "md";
  onRemove?: () => void;
  className?: string;
}

export function LabelChip({ label, size = "md", onRemove, className = "" }: Props) {
  const tone = labelTone(label.color);
  const textSize = size === "sm" ? "text-caption" : "text-meta";
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-pill px-2.5 py-1 ${textSize} font-medium leading-none ${className}`}
      style={{ background: tone.bg, color: tone.fg }}
    >
      {/* The padding keeps descenders inside the clip that truncate adds to a leading-none line. */}
      <span className="min-w-0 truncate py-0.5 -my-0.5">{label.name}</span>
      {onRemove && (
        <button
          type="button"
          aria-label={`Remove ${label.name} label`}
          onClick={(e) => {
            e.preventDefault();
            e.stopPropagation();
            onRemove();
          }}
          className="ml-0.5 leading-none hover:opacity-70"
        >
          ×
        </button>
      )}
    </span>
  );
}
