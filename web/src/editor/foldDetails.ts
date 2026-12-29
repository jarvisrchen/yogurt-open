// Folds the detail bullets nested under a top-level bullet in a read-only document, behind a chevron.
// Folding lives in decorations, so the markdown, the clipboard and exports always carry every bullet.
import { Extension, type Editor } from "@tiptap/core";
import type { Node as PMNode } from "@tiptap/pm/model";
import { Plugin, PluginKey } from "@tiptap/pm/state";
import { Decoration, DecorationSet } from "@tiptap/pm/view";

/** What the user opened or shut, by headline text and its count among equal ones, which survives the swap from streamed preview to merged document. */
type Overrides = ReadonlyMap<string, boolean>;

const key = new PluginKey<Overrides>("foldDetails");

interface Headline {
  key: string;
  text: string;
  pos: number;
  item: PMNode;
  details: PMNode;
  detailsPos: number;
  openByDefault: boolean;
}

/** Whether the user typed any of the words in `node`, whole lines or a few woven into the AI's. */
function hasOwnWords(node: PMNode): boolean {
  let found = false;
  node.descendants((n) => {
    if (n.isText && n.text!.trim() && !n.marks.some((m) => m.type.name === "aiGrey")) found = true;
    return !found;
  });
  return found;
}

function headlines(doc: PMNode, streaming: boolean): Headline[] {
  const out: Headline[] = [];
  const seen = new Map<string, number>();
  doc.forEach((list, listPos) => {
    if (list.type.name !== "bulletList" && list.type.name !== "orderedList") return;
    list.forEach((item, offset) => {
      const details = item.lastChild;
      if (item.childCount < 2 || !details?.type.name.endsWith("List")) return;
      const pos = listPos + 1 + offset;
      const text = item.firstChild!.textContent;
      const nth = seen.get(text) ?? 0;
      seen.set(text, nth + 1);
      out.push({
        key: `${nth}:${text}`,
        text,
        pos,
        item,
        details,
        detailsPos: pos + item.nodeSize - 1 - details.nodeSize,
        // The user's own words stay in view. A streamed preview has no grey marks yet, so it cannot tell whose they are.
        openByDefault: !streaming && hasOwnWords(details),
      });
    });
  });
  return out;
}

const isOpen = (h: Headline, overrides: Overrides) => overrides.get(h.key) ?? h.openByDefault;

/** `undefined` when nothing folds, else whether every headline is open. */
export function allDetailsOpen(editor: Editor): boolean | undefined {
  const all = headlines(editor.state.doc, editor.storage.foldDetails.streaming);
  const overrides = key.getState(editor.state);
  return all.length && overrides ? all.every((h) => isOpen(h, overrides)) : undefined;
}

export function setAllDetails(editor: Editor, open: boolean) {
  const next = new Map(headlines(editor.state.doc, false).map((h) => [h.key, open]));
  editor.view.dispatch(editor.state.tr.setMeta(key, next));
}

function set(editor: Editor, headline: string, open: boolean) {
  const next = new Map(key.getState(editor.state)).set(headline, open);
  editor.view.dispatch(editor.state.tr.setMeta(key, next));
}

function chevron(editor: Editor, h: Headline, open: boolean) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "details-toggle";
  button.contentEditable = "false";
  const n = h.details.childCount;
  button.setAttribute("aria-expanded", String(open));
  button.setAttribute("aria-label", `${n} ${n === 1 ? "detail" : "details"}: ${h.text}`);
  button.dataset.key = h.key;
  button.addEventListener("click", () => {
    set(editor, h.key, !open);
    // The widget is redrawn with its new state, so put focus back for the keyboard.
    editor.view.dom.querySelectorAll<HTMLElement>(".details-toggle").forEach((b) => {
      if (b.dataset.key === h.key) b.focus();
    });
  });
  return button;
}

export const FoldDetails = Extension.create({
  name: "foldDetails",
  addStorage: () => ({ streaming: false }),
  addProseMirrorPlugins() {
    const editor = this.editor;
    return [
      new Plugin<Overrides>({
        key,
        state: {
          init: () => new Map(),
          apply: (tr, overrides) => tr.getMeta(key) ?? overrides,
        },
        props: {
          decorations(state) {
            if (editor.isEditable) return null;
            const overrides = key.getState(state)!;
            return DecorationSet.create(state.doc, headlines(state.doc, editor.storage.foldDetails.streaming).flatMap((h) => {
              const open = isOpen(h, overrides);
              return [
                Decoration.node(h.pos, h.pos + h.item.nodeSize, { class: "has-details", "data-details": String(h.details.childCount) }),
                Decoration.widget(h.pos + 1, () => chevron(editor, h, open), {
                  side: -1, key: `${h.key}:${h.details.childCount}:${open}`, stopEvent: () => true, ignoreSelection: true,
                }),
                // `until-found` lets the browser's find-in-page reach a folded detail and open it.
                ...(open ? [] : [Decoration.node(h.detailsPos, h.detailsPos + h.details.nodeSize, { hidden: "until-found" })]),
              ];
            }));
          },
          handleDOMEvents: {
            beforematch: (view, event) => {
              const at = view.posAtDOM(event.target as Node, 0);
              const h = headlines(view.state.doc, false).find((x) => at > x.pos && at < x.pos + x.item.nodeSize);
              if (h) set(editor, h.key, true);
              return false;
            },
          },
        },
      }),
    ];
  },
});
