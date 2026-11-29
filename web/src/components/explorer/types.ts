/** Types shared by the file explorer */
import type { Located, Node, Shortcut } from "@/api";
import type { Picked } from "@/lib/span";

/**
 * A row of a list. `shortcut`: not an item but a shortcut in the folder (single-user mode: a mount or a link), which
 * only opens what it leads to; it is never among the explorer's `items`, so nothing else can be done with it
 */
export type Item = Node & Partial<Pick<Located, "location">> & { shortcut?: Shortcut };

/** The id of a shortcut's row: no item has it, so anything asked of the server about it finds nothing */
export const shortcutRowId = (s: Shortcut) => `shortcut:${s.via}:${s.target_id}:${s.name}`;

/** A shortcut as a row of the folder `folder` */
export function shortcutItem(s: Shortcut, folder: string | undefined): Item {
  return {
    id: shortcutRowId(s),
    parent_id: folder ?? null,
    kind: s.kind,
    name: s.name,
    size: 0,
    mime: "",
    created_at: 0,
    updated_at: 0,
    trashed_at: null,
    drive_id: null,
    owner_name: "",
    is_favorite: false,
    shortcut: s,
  };
}

/** Where a shortcut leads */
export const shortcutLink = (s: Shortcut) => (s.kind === "folder" ? `/files/${s.target_id}` : `/view/${s.target_id}`);

export type DialogState =
  | { t: "rename"; node: Pick<Node, "id" | "name"> }
  | { t: "batch-rename"; picked: Picked }
  | { t: "move" | "copy"; picked: Picked }
  | { t: "trash"; picked: Picked }
  | { t: "share"; node: Node }
  | { t: "s3"; nodeId: string }
  | { t: "ftp"; nodeId: string }
  | { t: "access"; nodeId: string }
  | { t: "pdf-organize"; node: Node }
  | { t: "pdf-extract"; node: Node }
  | { t: "pdf-split"; node: Node }
  | { t: "pdf-combine"; nodes: Node[] };

/** Inputs that take no typing: shortcuts keep working while one has the focus */
const NOT_TYPED = new Set(["checkbox", "radio", "button", "submit", "reset", "range", "color", "file"]);

/** Don't handle shortcuts while focus is in a text box */
export function isTyping(target: EventTarget | null) {
  const el = target as HTMLElement | null;
  if (!el) return false;
  if (el.tagName === "INPUT") return !NOT_TYPED.has((el as HTMLInputElement).type);
  return el.tagName === "TEXTAREA" || el.isContentEditable;
}
