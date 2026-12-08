import { useEffect, useRef, useState } from "react";
import { MoreHorizontal, Star, Tag } from "lucide-react";
import {
  copyMeetingMarkdown,
  revealMeetingInFinder,
  useToggleStarred,
} from "../../lib/api/meetings";
import { DeleteMeetingConfirm } from "./DeleteMeetingConfirm";
import type { Label } from "../../lib/api/labels";
import { LabelPicker } from "../labels/LabelPicker";
import { Slot, slots } from "../../slots";
import { CopyUrlButton } from "../CopyUrlButton";

interface Props {
  id: string;
  title: string;
  /** The path the row opens, so the copied link lands where a click would. */
  to: string;
  starred: boolean;
  labels: Label[];
  archived?: boolean;
  /** The meeting being recorded, which the server refuses to archive or export. */
  isLive?: boolean;
}

export function MeetingCardActions({ id, title, to, starred, labels, archived = false, isLive = false }: Props) {
  const [open, setOpen] = useState(false);
  const [labelPickerOpen, setLabelPickerOpen] = useState(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const star = useToggleStarred();

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (
        wrapperRef.current &&
        !wrapperRef.current.contains(e.target as Node)
      ) {
        setOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  const stop = (e: React.MouseEvent) => {
    e.preventDefault();
    e.stopPropagation();
  };

  const onToggleStar = (e: React.MouseEvent) => {
    stop(e);
    star.mutate({ id, starred: !starred });
  };
  const onCopy = async (e: React.MouseEvent) => {
    stop(e);
    setOpen(false);
    await copyMeetingMarkdown(id);
  };
  const onReveal = async (e: React.MouseEvent) => {
    stop(e);
    setOpen(false);
    await revealMeetingInFinder(id);
  };

  // Color only, so nothing shifts when the row is hovered.
  const tone = "text-quiet group-hover:text-ink group-focus-within:text-ink";
  const iconButton =
    "px-1.5 py-1 rounded-button not-data-result:hover:bg-line/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue/40";

  return (
    <div
      ref={wrapperRef}
      className="relative shrink-0 flex items-center"
      onClick={(e) => e.stopPropagation()}
    >
      <CopyUrlButton
        url={new URL(to, window.location.origin).href}
        idleTone={tone}
        className={iconButton}
      />
      <button
        type="button"
        aria-label="Edit labels"
        // LabelPicker's outside-click listener fires on mousedown, so stop it
        // here or the picker closes and reopens around this button.
        onMouseDown={stop}
        onClick={(e) => {
          stop(e);
          setLabelPickerOpen((o) => !o);
          setOpen(false);
        }}
        className={`${iconButton} ${tone}`}
      >
        <Tag size={16} aria-hidden />
      </button>
      <button
        type="button"
        aria-label={starred ? "Unstar meeting" : "Star meeting"}
        aria-pressed={starred}
        onClick={onToggleStar}
        disabled={star.isPending}
        className={`${iconButton} ${starred ? "text-straw" : tone}`}
      >
        <Star size={16} className={starred ? "fill-current" : undefined} aria-hidden />
      </button>
      <LabelPicker
        meetingId={id}
        selected={labels}
        archived={archived}
        open={labelPickerOpen}
        onClose={() => setLabelPickerOpen(false)}
        anchorClassName="absolute right-0 top-full mt-1 bg-card border border-line rounded-card shadow-pop py-1 min-w-55 z-20 text-ui"
      />
      <button
        type="button"
        aria-label="Meeting actions"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={(e) => {
          stop(e);
          setOpen((o) => !o);
          setLabelPickerOpen(false);
        }}
        className={`${iconButton} ${tone}`}
      >
        <MoreHorizontal size={18} aria-hidden />
      </button>
      {open && (
        <div
          role="menu"
          className="absolute right-0 top-full mt-1 bg-card border border-line rounded-card shadow-pop py-1 min-w-50 z-10 text-ui"
        >
          <button
            type="button"
            role="menuitem"
            onClick={onCopy}
            className="block w-full text-left px-3 py-2 text-ink hover:bg-paper"
          >
            Copy markdown
          </button>
          <button
            type="button"
            role="menuitem"
            onClick={onReveal}
            className="block w-full text-left px-3 py-2 text-ink hover:bg-paper"
          >
            Reveal in Finder
          </button>
          <Slot
            of={slots.libraryActions.card}
            id={id}
            title={title}
            labels={labels}
            archived={archived}
            isLive={isLive}
            close={() => setOpen(false)}
          />
          <DeleteMeetingConfirm
            id={id}
            variant="menuitem"
            onDeleted={() => setOpen(false)}
          />
        </div>
      )}
    </div>
  );
}
