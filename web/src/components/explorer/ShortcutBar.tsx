/** A folder's shortcuts above its list, where they can't be rows of it: a large folder, or one shown in groups (state.ts);
 * and a note of what the folder holds that isn't shown at all */
import { EyeOffIcon, Link2Icon } from "lucide-react";
import type { FolderShortcuts, LeftOut } from "@/api";
import { FileIcon } from "@/components/FileIcon";
import { t } from "@/lib/i18n";
import { formatList } from "@/lib/utils";
import type { Item } from "./types";

export function ShortcutBar({ items, onOpen, onOpenInNewTab }: { items: readonly Item[]; onOpen(n: Item): void; onOpenInNewTab(n: Item): void }) {
  return (
    <nav aria-label={t("Shortcuts")} className="flex flex-wrap items-center gap-1 border-b px-3 py-1.5 text-xs">
      <span className="mr-1 text-muted-foreground">{t("Shortcuts")}</span>
      {items.map((n) => (
        <button
          key={n.id}
          type="button"
          className="inline-flex max-w-56 items-center gap-1.5 rounded-md px-2 py-1 hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          title={n.shortcut?.via === "mount" ? t("A disk or folder mounted here") : t("A link to another place")}
          onClick={(e) => (e.ctrlKey || e.metaKey ? onOpenInNewTab(n) : onOpen(n))}
          onAuxClick={(e) => {
            if (e.button === 1) onOpenInNewTab(n);
          }}
        >
          <FileIcon node={n} className="size-4 shrink-0" />
          <span className="truncate">{n.name}</span>
          <Link2Icon aria-hidden="true" className="size-3 shrink-0 text-muted-foreground" />
        </button>
      ))}
    </nav>
  );
}

/** What the folder holds that isn't shown, as the note says it: the hidden files left out when they are hidden */
export function leftOutShown(found: Pick<FolderShortcuts, "left_out" | "left_out_total"> | undefined, hideHidden?: boolean) {
  const all = found?.left_out ?? [];
  const named = hideHidden ? all.filter((n) => !n.name.startsWith(".")) : all;
  return { named, total: Math.max(0, (found?.left_out_total ?? 0) - (all.length - named.length)) };
}

const REASONS: Record<LeftOut["reason"], () => string> = {
  link: () => t("links to places outside the folders shown"),
  mount: () => t("disks mounted here that aren't shown"),
  name: () => t("names that can't be shown"),
  other: () => t("items that are neither files nor folders"),
};

/** "2 items here aren't shown: links to places outside the folders shown", with their names on hover */
export function LeftOutNote({ named, total }: { named: readonly LeftOut[]; total: number }) {
  const reasons = formatList([...new Set(named.map((n) => n.reason))].map((r) => REASONS[r]()));
  const names = formatList(named.map((n) => n.name)) + (total > named.length ? " …" : "");
  return (
    <p role="note" title={names} className="flex items-center gap-1.5 border-b px-3 py-1.5 text-xs text-muted-foreground">
      <EyeOffIcon aria-hidden="true" className="size-3.5 shrink-0" />
      <span className="truncate">
        {reasons
          ? t("{n} item here isn't shown: {reasons}|{n} items here aren't shown: {reasons}", { n: total, reasons })
          : t("{n} item here isn't shown|{n} items here aren't shown", { n: total })}
      </span>
    </p>
  );
}
