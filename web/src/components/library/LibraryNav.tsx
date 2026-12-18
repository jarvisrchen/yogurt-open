import { useEffect, useState } from "react";
import { NavLink, useLocation, useNavigate } from "react-router";
import { ChevronRight, Plus, Star } from "lucide-react";
import { useCreateMeeting } from "../../lib/api/meetings";
import { isArchivedLabel, useCreateLabel, useLabels, useReorderLabels, type LabelWithCount } from "../../lib/api/labels";
import { LabelCap, useLabelCap } from "../labels/LabelCap";
import { SidebarLabelRow } from "./SidebarLabelRow";
import { keepSearch } from "./libraryReturn";
import { Button } from "../Button";
import { LABEL } from "../settings/labelClass";
import { getLabelSortMode, setLabelSortMode, sortLabels } from "../../lib/labelSort";
import { INLINE_INPUT } from "../field";
import { navRow, navScroll, useNavPill } from "../NavPill";
import { Slot, slots } from "../../slots";
import { Fold, FOLD_MS, reduced } from "../Fold";

const navClass =
  (layout: string, lit = false) =>
  ({ isActive }: { isActive: boolean }) =>
    `px-3 py-1.5 rounded-button text-ui ${layout} ${navRow(isActive ? "pill" : lit ? "lit" : "idle")}`;

const LABELS_SHOWN = 10;

/** The Meetings side of the sidebar, its own component so its pill's hook mounts and unmounts with the rows it measures, as `VoiceNav` does. */
export function LibraryNav() {
  const navigate = useNavigate();
  const createMeeting = useCreateMeeting();
  const labels = useLabels();
  const createLabel = useCreateLabel();
  const labelCap = useLabelCap();
  const reorderLabels = useReorderLabels();
  const [addingLabel, setAddingLabel] = useState(false);
  const [newLabelName, setNewLabelName] = useState("");
  const [sortMode, setSortMode] = useState(getLabelSortMode);
  const [dragIndex, setDragIndex] = useState<number | null>(null);
  const allSorted = sortLabels(labels.data ?? [], sortMode);
  const sortedLabels = allSorted.filter((l) => !isArchivedLabel(l));
  const moreLabels = sortedLabels.slice(LABELS_SHOWN);
  const archivedLabels = allSorted.filter(isArchivedLabel);
  const { pathname, search } = useLocation();
  const carry = keepSearch(search);
  const inArchive = pathname.startsWith("/archive");
  const [moreOpen, setMoreOpen] = useOpensOnArrival(
    pathname,
    moreLabels.some((l) => pathname === `/label/${l.id}` || pathname === `/archive/label/${l.id}`),
  );
  const [archivedOpen, setArchivedOpen] = useOpensOnArrival(
    pathname,
    archivedLabels.some((l) => pathname === `/archive/label/${l.id}`),
  );
  const { group, pill } = useNavPill(pathname, {
    inset: "inset-x-2",
    labels: [...sortedLabels.slice(0, moreOpen ? undefined : LABELS_SHOWN), ...(archivedOpen ? archivedLabels : [])]
      .map((l) => l.id)
      .join(),
  });

  // A label reached from elsewhere, like a meeting's chip, can sit below a short window's fold, so it scrolls into view once its group has unfolded.
  // A cold load has no row to scroll to until the labels arrive.
  const labelsLoaded = labels.data !== undefined;
  useEffect(() => {
    const t = setTimeout(
      () => group.current?.querySelector('[aria-current="page"]')?.scrollIntoView?.({ block: "nearest" }),
      reduced() ? 0 : FOLD_MS,
    );
    return () => clearTimeout(t);
  }, [pathname, labelsLoaded]);

  function handleDrop(targetIndex: number) {
    if (dragIndex === null || dragIndex === targetIndex) {
      setDragIndex(null);
      return;
    }
    // Reorder numbers every id it gets, so the hidden archived labels keep their slots around the move.
    const ids = allSorted.map((l) => l.id);
    const moved = sortedLabels[dragIndex].id;
    ids.splice(ids.indexOf(moved), 1);
    const target = ids.indexOf(sortedLabels[targetIndex].id);
    ids.splice(dragIndex < targetIndex ? target + 1 : target, 0, moved);
    reorderLabels.mutate(ids);
    setDragIndex(null);
  }

  function commitNewLabel() {
    const name = newLabelName.trim();
    if (name.length > 0) {
      // A name already taken returns that label, so an archived one opens its group to show where it went.
      createLabel.mutate(
        { name },
        {
          onSuccess: (l) => {
            if (archivedLabels.some((a) => a.id === l.id)) setArchivedOpen(true);
            else if (sortLabels([...sortedLabels.filter((x) => x.id !== l.id), l], sortMode).findIndex((x) => x.id === l.id) >= LABELS_SHOWN)
              setMoreOpen(true);
          },
        },
      );
    }
    setNewLabelName("");
    setAddingLabel(false);
  }

  function labelRow(l: LabelWithCount, i: number) {
    return (
      <div
        key={l.id}
        draggable={sortMode === "custom"}
        onDragStart={() => setDragIndex(i)}
        onDragOver={(e) => {
          if (sortMode === "custom") e.preventDefault();
        }}
        onDrop={() => handleDrop(i)}
        onDragEnd={() => setDragIndex(null)}
        className={dragIndex === i ? "opacity-50" : undefined}
      >
        <SidebarLabelRow label={l} inArchive={inArchive} />
      </div>
    );
  }

  // Named only for its own trip, so the button glides into the live page's recording control.
  const [starting, setStarting] = useState(false);

  const handleNew = async () => {
    try {
      const m = await createMeeting.mutateAsync(undefined);
      setStarting(true);
      navigate(`/meeting/${m.id}`, { state: { autoStart: true } });
    } catch (e) {
      console.error("create meeting failed", e);
    }
  };

  return (
    <>
      <div className="px-4">
        <Button
          onClick={handleNew}
          disabled={createMeeting.isPending}
          className="w-full"
          style={starting ? { viewTransitionName: "record-control" } : undefined}
        >
          <Plus size={16} aria-hidden />
          New meeting
        </Button>
      </div>

      <div className={navScroll}>
        <div ref={group} className="relative">
          {pill}
          <nav className="px-2 flex flex-col gap-0.5">
            <NavLink to={`/${carry}`} end className={navClass("")}>
              All meetings
            </NavLink>
            <NavLink to={`/starred${carry}`} className={navClass("flex items-center gap-1.5")}>
              <Star size={14} className="shrink-0 fill-current" aria-hidden />
              Starred
            </NavLink>
            <Slot of={slots.librarySidebar.nav} />
          </nav>

          <div className={`relative px-5 pt-5 pb-1 flex items-center justify-between ${LABEL}`}>
            <span>Labels</span>
            <div className="flex items-center gap-1">
              <select
                aria-label="Sort labels"
                value={sortMode}
                onChange={(e) => {
                  const mode = e.target.value as typeof sortMode;
                  setSortMode(mode);
                  setLabelSortMode(mode);
                }}
                className="text-caption text-mut bg-transparent border-none text-right focus:outline-none cursor-pointer"
              >
                <option value="alpha">A-Z</option>
                <option value="updated">Last updated</option>
                <option value="custom">Custom</option>
              </select>
              <button
                type="button"
                aria-label="New label"
                onClick={() => {
                  setNewLabelName("");
                  setAddingLabel(labelCap === null || !addingLabel);
                }}
                disabled={createLabel.isPending}
                className="text-mut hover:text-ink disabled:opacity-50"
              >
                <Plus size={12} aria-hidden />
              </button>
            </div>
          </div>
          <div className="px-2 flex flex-col gap-0.5">
            {addingLabel && labelCap !== null && <LabelCap count={labelCap} className="px-3 py-1" />}
            {addingLabel && labelCap === null && (
              <div className="px-3 py-1">
                <input
                  autoFocus
                  placeholder="Label name"
                  value={newLabelName}
                  onChange={(e) => setNewLabelName(e.target.value)}
                  onBlur={commitNewLabel}
                  disabled={createLabel.isPending}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") commitNewLabel();
                    if (e.key === "Escape") {
                      setNewLabelName("");
                      setAddingLabel(false);
                    }
                  }}
                  className={INLINE_INPUT}
                />
              </div>
            )}
            {sortedLabels.length === 0 && archivedLabels.length === 0 && !addingLabel ? (
              <p className="px-3 py-1 text-meta text-mut">No labels yet</p>
            ) : (
              sortedLabels.slice(0, LABELS_SHOWN).map(labelRow)
            )}
            {moreLabels.length > 0 && (
              <>
                {/* The negative margin takes back the list's gap above the fold, so nothing jumps when the shut fold unmounts. */}
                <Fold open={moreOpen} className="-mt-0.5">
                  <div className="pt-0.5 flex flex-col gap-0.5">
                    {moreLabels.map((l, i) => labelRow(l, LABELS_SHOWN + i))}
                  </div>
                </Fold>
                <GroupToggle
                  open={moreOpen}
                  onClick={() => setMoreOpen(!moreOpen)}
                  label={moreOpen ? "Show less" : "Show more"}
                  count={moreOpen ? undefined : moreLabels.length}
                  aria-label={moreOpen ? undefined : `Show more, ${moreLabels.length} label${moreLabels.length === 1 ? "" : "s"}`}
                />
              </>
            )}
            {archivedLabels.length > 0 && (
              <>
                <GroupToggle
                  open={archivedOpen}
                  onClick={() => setArchivedOpen(!archivedOpen)}
                  label="Archived labels"
                  count={archivedLabels.length}
                />
                {archivedOpen && archivedLabels.map((l) => <SidebarLabelRow key={l.id} label={l} inArchive />)}
              </>
            )}
          </div>
          <Slot of={slots.librarySidebar.groups} />
        </div>
      </div>
    </>
  );
}

/**
 * Set during render, so the selected row never paints hidden: the group opens once per arrival on one of its labels, and can be closed there.
 * Cleared on leaving, since the sidebar stays mounted across pages and Back to the same label is a new arrival.
 */
function useOpensOnArrival(pathname: string, arrived: boolean) {
  const [open, setOpen] = useState(false);
  const [openedFor, setOpenedFor] = useState<string | null>(null);
  if (arrived && openedFor !== pathname) {
    setOpenedFor(pathname);
    setOpen(true);
  } else if (!arrived && openedFor !== null) setOpenedFor(null);
  return [open, setOpen] as const;
}

function GroupToggle({
  open,
  onClick,
  label,
  count,
  "aria-label": ariaLabel,
}: {
  open: boolean;
  onClick: () => void;
  label: string;
  count?: number;
  "aria-label"?: string;
}) {
  return (
    <button
      type="button"
      aria-expanded={open}
      aria-label={ariaLabel}
      onClick={onClick}
      className="flex items-center gap-1 px-3 py-1.5 rounded-button text-meta text-mut hover:text-ink focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue/40"
    >
      <ChevronRight size={12} aria-hidden className={`shrink-0 transition-transform ${open ? "rotate-90" : ""}`} />
      <span className="flex-1 text-left">{label}</span>
      {/* The trailing gap lines the count up with the label rows' counts, which sit left of their options button. */}
      {count !== undefined && <span className="text-caption mr-5.5">{count}</span>}
    </button>
  );
}
