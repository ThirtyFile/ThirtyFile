/** A folder's shortcuts above its list, where they can't be rows of it: a large folder, or one shown in groups (state.ts) */
import { Link2Icon } from "lucide-react";
import { FileIcon } from "@/components/FileIcon";
import { t } from "@/lib/i18n";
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
