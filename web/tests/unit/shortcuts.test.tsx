// Shortcuts in a folder (single-user mode: mounts and links, explorer/types.ts): rows that only open what they lead to.
// They are never among the explorer's items, so no command reaches the disk behind them; in a large folder, whose
// positions are the server's, they show above the list instead of in it.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";
import type { Me, Node, Shortcut } from "@/api";
import type { ExplorerProps } from "@/components/Explorer";
import type { SparseList } from "@/lib/windows";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

vi.mock("sonner", () => ({ toast: Object.assign(vi.fn<() => void>(), { success: vi.fn<() => void>(), error: vi.fn<() => void>() }) }));
vi.mock("@/lib/errorReport", () => ({ reportShown: vi.fn<() => void>() }));
const me = vi.hoisted(() => ({ id: 1, username: "local", role: "user", can_write: true, can_delete: true, can_share: false, single_user: true }));
vi.mock("@/lib/session", async () => {
  const { useState: state } = await import("react");
  return { useMe: () => me as unknown as Me, usePersisted: <T,>(_key: string, initial: T) => state(initial) };
});
const openFile = vi.hoisted(() => vi.fn<(path: string) => void>());
vi.mock("@/tabs", () => ({ useTabActions: () => ({ openFile }) }));
const navigate = vi.hoisted(() => vi.fn<(path: string) => void>());
vi.mock("react-router", () => ({ useNavigate: () => navigate }));

const { useExplorerState } = await import("@/components/explorer/state");
const { useExplorerActions } = await import("@/components/explorer/actions");

const node = (id: string, kind: Node["kind"] = "file"): Node => ({
  id,
  parent_id: "home",
  kind,
  name: kind === "folder" ? id : `${id}.txt`,
  size: 1,
  mime: "",
  created_at: 1_700_000_000,
  updated_at: 1_700_000_000,
  trashed_at: null,
  drive_id: "drive",
  owner_name: "local",
  is_favorite: false,
});
const ITEMS = [node("projects", "folder"), node("notes")];
const SHORTCUTS: Shortcut[] = [
  { name: "skills", kind: "folder", target_id: "skills-root", via: "mount" },
  { name: "todo.txt", kind: "file", target_id: "todo", via: "link" },
];
const sparse = (complete: boolean): SparseList<Node> => ({
  at: ITEMS,
  total: complete ? ITEMS.length : 2000,
  loaded: ITEMS,
  index: new Map(ITEMS.map((n, i) => [n.id, i])),
  complete,
  show: vi.fn<(first: number, last: number) => void>(),
  locate: () => Promise.resolve(null),
});

type Hooks = { s: ReturnType<typeof useExplorerState>; a: ReturnType<typeof useExplorerActions> };
const out: { current: Hooks | null } = { current: null };
let props: ExplorerProps;
function Harness() {
  const s = useExplorerState(props);
  const a = useExplorerActions(props, s);
  out.current = { s, a };
  return null;
}
const hooks = () => out.current!;

let root: Root;
async function show(list: SparseList<Node>) {
  props = { items: ITEMS, list, shortcuts: SHORTCUTS, loading: false, folderId: "home", role: "owner", crumbs: [{ label: "Home" }], sort: { key: "name", order: "asc" } };
  root = createRoot(document.createElement("div"));
  await act(async () =>
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <Harness />
      </QueryClientProvider>,
    ),
  );
}
beforeEach(() => vi.clearAllMocks());
afterEach(() => act(() => root.unmount()));

describe("shortcuts in a folder", () => {
  test("are rows at the top of a folder all loaded, never items", async () => {
    await show(sparse(true));
    const { s } = hooks();
    expect(s.shown.map((n) => n?.name)).toEqual(["skills", "todo.txt", "projects", "notes.txt"]);
    expect(s.items.map((n) => n.id)).toEqual(["projects", "notes"]);
    expect(s.shortcutBar).toEqual([]);
    // Select all takes the items only
    act(() => hooks().s.selectAll());
    expect(hooks().s.selectedNodes.map((n) => n.id)).toEqual(["projects", "notes"]);
  });

  test("selected alone, one is no item to act on, and opening it opens what it leads to", async () => {
    await show(sparse(true));
    const [skills, todo] = hooks().s.shown;
    act(() => hooks().s.setSelected(new Set([skills!.id])));
    expect(hooks().s.single).toBeNull();
    expect(hooks().s.count).toBe(0);
    expect(hooks().s.shortcut?.name).toBe("skills");
    act(() => hooks().a.open(skills!));
    expect(navigate).toHaveBeenCalledWith("/files/skills-root");
    act(() => hooks().a.open(todo!));
    expect(openFile).toHaveBeenCalledWith("/view/todo");
  });

  test("in a large folder, they are above the list and its positions stay the server's", async () => {
    const list = sparse(false);
    await show(list);
    const { s } = hooks();
    expect(s.shown.map((n) => n?.name)).toEqual(["projects", "notes.txt"]);
    expect(s.shortcutBar.map((n) => n.name)).toEqual(["skills", "todo.txt"]);
    s.onShow(0, 1);
    expect(list.show).toHaveBeenCalledWith(0, 1);
  });

  test("in a folder all loaded, the positions in view are the list's own", async () => {
    const list = sparse(true);
    await show(list);
    hooks().s.onShow(2, 3);
    expect(list.show).toHaveBeenCalledWith(0, 1);
  });
});
