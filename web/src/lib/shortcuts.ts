//! The shortcuts of a folder (single-user mode: mounts and links that open elsewhere, server nodes/shortcuts.rs), asked
//! for with the folder's lists (under `keys.children`), so they are refreshed with them. The answer is an object, not a
//! list: what updates the cached lists of items (lib/queries) leaves it alone.

import { useQuery } from "@tanstack/react-query";
import { api } from "@/api";
import { keys } from "@/api/queryKeys";
import { useMe } from "@/lib/session";

export function useShortcuts(folder: string | undefined, enabled = true) {
  const me = useMe();
  const q = useQuery({
    queryKey: [...keys.children(folder), "shortcuts"],
    queryFn: async ({ signal }) => ({ shortcuts: await api.shortcuts(folder!, signal) }),
    enabled: enabled && !!folder && !!me.single_user,
  });
  return q.data?.shortcuts;
}
