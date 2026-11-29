// Single-user mode set to keep no history (`THIRTYFILE_KEEP_HISTORY=false`): there is no trash, so deleting is for good.
// The server deletes what is put in the trash right away; the explorer says so and offers nothing to undo.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, test, vi } from "vite-plus/test";
import { api, type Me, type Node } from "@/api";
import type { ExplorerProps } from "@/components/Explorer";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const toast = vi.hoisted(() =>
  Object.assign(vi.fn<(...a: unknown[]) => void>(), {
    success: vi.fn<(...a: unknown[]) => void>(),
    error: vi.fn<(...a: unknown[]) => void>(),
    loading: vi.fn<(...a: unknown[]) => void>(),
    dismiss: vi.fn<(...a: unknown[]) => void>(),
  }),
);
vi.mock("sonner", () => ({ toast }));
const confirm = vi.hoisted(() => vi.fn<(o: unknown) => Promise<boolean>>());
vi.mock("@/lib/confirm", () => ({ confirm }));
const undo = vi.hoisted(() => vi.fn<(...a: unknown[]) => void>());
vi.mock("@/lib/undo", async (load) => ({ ...(await load<typeof import("@/lib/undo")>()), toastWithUndo: undo }));
vi.mock("@/lib/errorReport", () => ({ reportShown: vi.fn<() => void>() }));
const me = vi.hoisted(() => ({
  id: 1,
  username: "local",
  role: "user",
  can_write: true,
  can_delete: true,
  can_share: false,
  single_user: true,
  keeps_history: false,
  trash_days: 30,
}));
vi.mock("@/lib/session", async () => {
  const { useState: state } = await import("react");
  return { useMe: () => me as unknown as Me, usePersisted: <T,>(_key: string, initial: T) => state(initial) };
});
vi.mock("@/tabs", () => ({ useTabActions: () => ({ openFile: vi.fn<(path: string) => void>() }) }));
vi.mock("react-router", () => ({ useNavigate: () => vi.fn<(path: string) => void>() }));

const { useExplorerState } = await import("@/components/explorer/state");
const { useExplorerActions } = await import("@/components/explorer/actions");

const node: Node = {
  id: "a",
  parent_id: "home",
  kind: "file",
  name: "a.txt",
  size: 1,
  mime: "text/plain",
  created_at: 1_700_000_000,
  updated_at: 1_700_000_000,
  trashed_at: null,
  drive_id: "drive",
  owner_name: "local",
  is_favorite: false,
};
const props: ExplorerProps = { items: [node], loading: false, folderId: "home", role: "owner", crumbs: [{ label: "Home" }], sort: { key: "name", order: "asc" } };

const out: { current: ReturnType<typeof useExplorerActions> | null } = { current: null };
function Harness() {
  const s = useExplorerState(props);
  out.current = useExplorerActions(props, s);
  return null;
}

let root: Root;
beforeEach(async () => {
  vi.clearAllMocks();
  confirm.mockResolvedValue(true);
  root = createRoot(document.createElement("div"));
  await act(async () =>
    root.render(
      <QueryClientProvider client={new QueryClient()}>
        <Harness />
      </QueryClientProvider>,
    ),
  );
});
afterEach(() => act(() => root.unmount()));

describe("without a trash", () => {
  test("deleting is for good, with nothing to undo", async () => {
    const trash = vi.spyOn(api, "trash").mockResolvedValue(undefined);
    const forever = vi.spyOn(api, "deleteForever");
    await act(() => out.current!.trash({ ids: ["a"], span: null, count: 1 }));
    expect(trash).toHaveBeenCalledWith(["a"]);
    expect(forever).not.toHaveBeenCalled();
    expect(undo).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledWith("Permanently deleted");
  });

  test("Shift+Delete deletes once, not again from a trash that isn't there", async () => {
    const trash = vi.spyOn(api, "trash").mockResolvedValue(undefined);
    const forever = vi.spyOn(api, "deleteForever");
    await act(() => out.current!.deleteForever({ ids: ["a"], span: null, count: 1 }));
    expect(trash).toHaveBeenCalledWith(["a"]);
    expect(forever).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledWith("Permanently deleted");
  });
});
