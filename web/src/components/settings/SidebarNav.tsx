import { Fragment, useLayoutEffect, useRef, useState } from "react";
import { Link, useLocation } from "react-router";
import { ArrowLeft, Search, X } from "lucide-react";
import type { SettingsView } from "../../lib/api/settings";
import { searchSettings } from "./settingSearch";
import { fieldClassName, NO_PASSWORD_MANAGER } from "../field";
import { Pill } from "../Pill";
import { NewPill } from "./NewPill";
import { useLibraryBack } from "../library/libraryReturn";
import { Shimmer } from "../Shimmer";
import { navRow, useNavPill } from "../NavPill";
import { slots, type SettingsSectionSlot } from "../../slots";

// The 212px width matches the Library sidebar, but the components are deliberately
// not shared because the section lists differ.
// The `→` in the caption is U+2192, never ASCII `->`.

interface Props {
  active: string;
  onChange: (s: string, search?: boolean) => void;
  /** Keep the section list in place while settings load. */
  settings?: SettingsView;
}

export const SECTIONS: { id: string; label: string; Badge?: SettingsSectionSlot["Badge"] }[] = [
  { id: "transcription", label: "Transcription" },
  { id: "model", label: "Model" },
  { id: "audio", label: "Audio" },
  { id: "voice", label: "Voice" },
  { id: "general", label: "General" },
  ...slots.settingsSections,
  { id: "import", label: "Import" },
  { id: "about", label: "About" },
];

export function SidebarNav({ active, onChange, settings }: Props) {
  const { providers, paths } = settings ?? {};
  const libraryBack = useLibraryBack();
  const [query, setQuery] = useState("");
  const [highlight, setIndex] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const pending = useRef<string | null>(null);
  const location = useLocation();
  const searching = !!query.trim();
  const { group, pill } = useNavPill(active, { inset: "inset-x-3", labels: String(searching) });
  const results = searching ? searchSettings(SECTIONS, query.trim(), settings) : [];
  const index = results[highlight] ? highlight : 0;
  const selected = results[index] && `setting-option-${index}`;

  function changeQuery(value: string) {
    setQuery(value);
    setIndex(0);
  }

  function pick(result: typeof results[number]) {
    changeQuery("");
    pending.current = result.target;
    onChange(result.id, true);
  }

  useLayoutEffect(() => {
    if (selected) document.getElementById(selected)?.scrollIntoView?.({ block: "nearest" });
  }, [selected, query]);

  useLayoutEffect(() => {
    const target = pending.current;
    if (target === null) return;
    pending.current = null;
    const main = document.getElementById("settings-content");
    if (!main) return;
    function focus(row: HTMLElement) {
      row.tabIndex = -1;
      row.focus({ preventScroll: true });
      const tall = row.offsetHeight >= window.innerHeight;
      row.scrollIntoView?.({ block: row === main || tall ? "start" : "center" });
    }
    const findRow = () => document.getElementById(`setting-${target}`);
    let row = findRow() ?? main;
    focus(row);
    if (!target) return;
    // Voice models and permissions can mount above the destination after navigation.
    let top = row.offsetTop;
    const observer = new MutationObserver(() => {
      if (document.activeElement !== row) return observer.disconnect();
      const ready = findRow();
      if (ready && (ready !== row || ready.offsetTop !== top)) {
        row = ready;
        top = row.offsetTop;
        focus(row);
      }
    });
    observer.observe(main, { childList: true, subtree: true });
    return () => observer.disconnect();
  }, [location.key]);
  // Local-only holds iff no active provider points to a non-localhost host.
  const localOnly = !!providers && !providers.some(
    (p) => p.is_active && !/localhost|127\.0\.0\.1/.test(p.base_url),
  );

  const badge = slots.useSidebarBadge();

  return (
    <nav
      className="vt-settings-nav sticky top-0 h-screen overflow-y-auto w-53 shrink-0 bg-paper border-r border-line flex flex-col"
      aria-label="Settings sections"
    >
      <header className="px-5 pt-6 pb-2 space-y-3">
        <Link
          {...libraryBack}
          className="inline-flex items-center gap-1.5 text-ui font-medium text-mut hover:text-ink transition-colors"
          aria-label="Back to library"
        >
          <ArrowLeft size={16} aria-hidden />
          <span>Library</span>
        </Link>
        <h1 className="heading-wordmark">
          Settings
        </h1>
        <div className="relative">
          <Search size={15} aria-hidden className="absolute left-2 top-1/2 -translate-y-1/2 text-mut pointer-events-none" />
          <input
            ref={input}
            role="combobox"
            aria-label="Search settings"
            aria-autocomplete="list"
            aria-expanded={searching}
            aria-controls={searching ? "setting-results" : undefined}
            aria-activedescendant={selected}
            placeholder="Search settings"
            autoComplete="off"
            {...NO_PASSWORD_MANAGER}
            disabled={!providers}
            className={fieldClassName("sm", "w-full pl-7! pr-7! placeholder:text-mut!")}
            value={query}
            onChange={(e) => changeQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing) return;
              if (e.key === "Escape") changeQuery("");
              if (!results.length) return;
              if (e.key === "Enter") pick(results[index]);
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                setIndex((index + (e.key === "ArrowDown" ? 1 : -1) + results.length) % results.length);
              }
            }}
          />
          {query && (
            <button
              type="button"
              aria-label="Clear search"
              className="absolute inset-y-0 right-0 px-2 text-mut hover:text-ink"
              onClick={() => { changeQuery(""); input.current?.focus(); }}
            >
              <X size={14} aria-hidden />
            </button>
          )}
        </div>
      </header>
      {searching && (
        <div className="flex-1 overflow-y-auto px-3 py-2">
          <ul id="setting-results" role="listbox" aria-label="Matching settings">
            {results.map((result, i) => (
              <li
                key={result.id + result.target}
                id={`setting-option-${i}`}
                role="option"
                aria-selected={index === i}
                onClick={() => pick(result)}
                className={`cursor-pointer rounded-button px-3 py-2 text-ui ${navRow(index === i ? "lit" : "idle")}`}
              >
                {result.label}
                {result.target && <span className="block text-meta text-mut font-normal">{result.section}</span>}
              </li>
            ))}
          </ul>
          {!results.length && <p role="status" className="px-3 text-ui text-mut">No matching settings</p>}
        </div>
      )}
      <div ref={group} hidden={searching} className="relative flex-1">
        {pill}
        <ul className="py-4 px-3 space-y-1">
          {SECTIONS.map((s) => (
            <li key={s.id}>
              <button
                type="button"
                onClick={() => onChange(s.id)}
                aria-current={active === s.id ? "page" : undefined}
                className={`w-full text-left px-3 py-2 rounded-button text-ui ${active === s.id ? navRow("pill") : `${navRow("idle")} font-medium`}`}
              >
                {s.label}
                {s.id === "voice" && settings?.general.voice_enabled === false && <NewPill active={active === s.id} />}
                {s.Badge && <s.Badge active={active === s.id} />}
              </button>
            </li>
          ))}
        </ul>
      </div>
      <footer hidden={searching} className="p-4 border-t border-line space-y-2">
        {(badge || localOnly) && (
          <span data-testid={badge ? "sidebar-badge" : "local-only-pill"} className="inline-block">
            <Pill tone="matcha" className="text-ink!">
              <span className="w-1.5 h-1.5 rounded-pill bg-matcha" />
              {badge ?? "Local-only · on"}
            </Pill>
          </span>
        )}
        {paths ? (
          <div className="text-ui text-mut leading-relaxed">
            keys → <PathCode path={paths.keys} />
            <br />
            data → <PathCode path={`${paths.data_dir}/`} />
          </div>
        ) : (
          <div aria-hidden className="text-ui leading-relaxed">
            <div className="h-5.25 flex items-center"><Shimmer className="h-2.25 w-[70%]" /></div>
            <div className="h-5.25 flex items-center"><Shimmer className="h-2.25 w-[58%]" /></div>
          </div>
        )}
      </footer>
    </nav>
  );
}

/** Wraps a long path after a `/` rather than mid-name. `<wbr>` keeps a copied path clean. */
function PathCode({ path }: { path: string }) {
  return (
    <code className="font-mono [overflow-wrap:anywhere]">
      {path.split("/").map((seg, i) => (
        <Fragment key={i}>
          {i > 0 && (
            <>
              /<wbr />
            </>
          )}
          {seg}
        </Fragment>
      ))}
    </code>
  );
}
