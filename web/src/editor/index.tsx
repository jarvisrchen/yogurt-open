import { useEditor, EditorContent, type Editor } from "@tiptap/react";
import { useEffect, useRef, type ReactNode } from "react";
import { yogurtExtensions } from "./extensions";
import { allDetailsOpen, setAllDetails } from "./foldDetails";
import { markdownToHtml, docToMarkdown } from "./markdown";

export interface YogurtEditorProps {
  initialMarkdown?: string;
  enrichedMarkdown?: string;
  /** Raise it to show `enrichedMarkdown` again when it equals the last one passed but the editor has moved on. */
  enrichedRevision?: number;
  editable?: boolean;
  onChange?: (markdown: string) => void;
  onTranscriptLinkClick?: (tsSeconds: number) => void;
  className?: string;
  /** Placeholder text never enters the document, so it cannot leak into notes_md or the LLM prompt. */
  placeholder?: string;
  streaming?: boolean;
  renderDecorations?: (editor: Editor) => ReactNode;
}

export function YogurtEditor(props: YogurtEditorProps) {
  const {
    initialMarkdown = "",
    enrichedMarkdown,
    enrichedRevision,
    editable = true,
    onChange,
    onTranscriptLinkClick,
    className,
    placeholder,
    streaming = false,
  } = props;

  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;
  const onLinkRef = useRef(onTranscriptLinkClick);
  onLinkRef.current = onTranscriptLinkClick;
  // Markdown last emitted via `onChange`. Hosts pass it back as `enrichedMarkdown`, and without this guard
  // every keystroke round-trips through setContent, trimming the trailing space and resetting the caret.
  const lastEmittedRef = useRef<string | null>(null);
  const lastStreamPaintRef = useRef<number | null>(null);
  const streamTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const editor = useEditor({
    extensions: yogurtExtensions({ placeholder }),
    editable,
    content: markdownToHtml(initialMarkdown, !editable),
    onUpdate: ({ editor }) => {
      if (!onChangeRef.current) return;
      try {
        const md = docToMarkdown(editor.state.doc);
        lastEmittedRef.current = md;
        onChangeRef.current(md);
      } catch {
        // Serialization should never throw, but a crash on every keystroke would take down the host.
      }
    },
  });

  // useEditor applies `editable` only at creation, so sync later flips (read-only while the preview streams).
  useEffect(() => {
    // Pass false so a programmatic mode swap does not emit onUpdate and mark the host dirty.
    editor?.setEditable(editable, false);
  }, [editor, editable]);

  useEffect(() => {
    if (streamTimerRef.current !== null) {
      clearTimeout(streamTimerRef.current);
      streamTimerRef.current = null;
    }
    if (!editor) return;
    editor.storage.foldDetails.streaming = streaming;
    if (enrichedMarkdown == null) return;
    if (enrichedMarkdown === lastEmittedRef.current) return;
    lastEmittedRef.current = null;

    const apply = () => {
      // Only the user's own notes are editable.
      const html = markdownToHtml(enrichedMarkdown, !editable);
      // false: the server-sent doc must not round-trip back through onChange.
      editor.commands.setContent(html, false);
    };

    if (!streaming) {
      lastStreamPaintRef.current = null;
      apply();
      return;
    }

    // Empty snapshots arrive while the server strips `template:`/`titles:` header lines.
    // Don't latch the throttle clock on them so the first non-empty content paints immediately.
    if (enrichedMarkdown.length === 0) {
      apply();
      return;
    }

    // While streaming a long summary, full markdown->DOMPurify->ProseMirror rebuilds scale with
    // total text so far. Paint the first frame right away, then coalesce later snapshots on an
    // adaptive cadence so the editor stays responsive without dropping the trailing update.
    const cadenceMs = enrichedMarkdown.length > 4000 ? 280 : enrichedMarkdown.length > 1500 ? 180 : 120;
    const now = performance.now();
    const elapsed = lastStreamPaintRef.current === null ? Infinity : now - lastStreamPaintRef.current;
    if (elapsed >= cadenceMs) {
      lastStreamPaintRef.current = now;
      apply();
      return;
    }
    streamTimerRef.current = setTimeout(() => {
      streamTimerRef.current = null;
      lastStreamPaintRef.current = performance.now();
      apply();
    }, cadenceMs - elapsed);

    return () => {
      if (streamTimerRef.current !== null) {
        clearTimeout(streamTimerRef.current);
        streamTimerRef.current = null;
      }
    };
  }, [editor, enrichedMarkdown, editable, streaming, enrichedRevision]);

  useEffect(() => {
    if (!editor) return;
    const dom = editor.view.dom;

    const handleActivate = (target: EventTarget | null) => {
      if (!(target instanceof HTMLElement)) return;
      const link = target.closest("[data-transcript-link]");
      if (!link) return;
      const raw = link.getAttribute("data-ts");
      const ts = Number(raw ?? "");
      if (!Number.isFinite(ts)) return;
      onLinkRef.current?.(ts);
    };

    const click = (e: MouseEvent) => handleActivate(e.target);
    const keydown = (e: KeyboardEvent) => {
      if (e.key !== "Enter" && e.key !== " ") return;
      handleActivate(e.target);
    };
    dom.addEventListener("click", click);
    dom.addEventListener("keydown", keydown);
    return () => {
      dom.removeEventListener("click", click);
      dom.removeEventListener("keydown", keydown);
    };
  }, [editor]);

  // TipTap 2's useEditor re-renders on every transaction, so this stays current.
  const allOpen = editor && !editable ? allDetailsOpen(editor) : undefined;

  // 660px is the PRD note column width.
  return (
    <div
      className={`yogurt-editor ${className ?? ""}`}
      style={{ maxWidth: "660px", margin: "0 auto" }}
      data-testid="yogurt-editor"
      {...(streaming ? { "data-streaming": "" } : {})}
    >
      {editor && !editable && !streaming && allOpen !== undefined && (
        <div className="flex justify-end">
          <button type="button" className="details-all" onClick={() => setAllDetails(editor, !allOpen)}>
            {allOpen ? "Collapse all" : "Expand all"}
          </button>
        </div>
      )}
      <EditorContent editor={editor} />
      {editor && !editable && !streaming && props.renderDecorations?.(editor)}
    </div>
  );
}
