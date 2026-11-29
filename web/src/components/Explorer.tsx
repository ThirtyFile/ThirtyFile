import { useMemo, useRef, type ReactNode } from "react";
import { FolderOpenIcon, UploadCloudIcon, type LucideIcon } from "lucide-react";
import { privateSource, type FolderShortcuts, type LinkMakers, type Node, type Role, type Shortcut, type SortKey, type SortOrder } from "@/api";
import { Button } from "@/components/ui/button";
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "@/components/ui/context-menu";
import { Skeleton } from "@/components/ui/skeleton";
import { DetailsPane } from "@/components/DetailsPane";
import { ItemError } from "@/components/ErrorState";
import { FileList, type FileListProps } from "@/components/FileList";
import { ColumnsView } from "@/components/columns/ColumnsView";
import { MarqueeBox, useMarquee, type MeasureHits } from "@/components/useMarquee";
import { Frame, type Crumb } from "@/components/Frame";
import { setClipboard } from "@/lib/clipboard";
import { t } from "@/lib/i18n";
import type { SparseList } from "@/lib/windows";
import type { Trail } from "@/lib/columns";
import { formatBytes } from "@/lib/utils";
import { filesFromInput, uploadFiles } from "@/uploads";
import { useExplorerState } from "./explorer/state";
import { useExplorerActions } from "./explorer/actions";
import { explorerMenus } from "./explorer/menus";
import { ExplorerDialogs } from "./explorer/dialogs";
import { SelectionBar } from "./explorer/selectionBar";
import { useMediaQuery } from "@/lib/focus";
import { shortcutLink, type Item } from "./explorer/types";
import { LeftOutNote, ShortcutBar, leftOutShown } from "./explorer/ShortcutBar";

export interface ExplorerProps {
  /** Notice shown above the file list (e.g. storage service offline) */
  notice?: ReactNode;
  /** What the search box says it searches, when it isn't the folder shown or everywhere (search results in a folder) */
  searchPlaceholder?: string;
  /** Why the storage service is offline: disables uploads (new folder and paste only touch the database, so they still work) */
  offline?: string | null;
  /** The items loaded (a large folder, with `list`, has only some of them) */
  items: Item[];
  /** A large folder loaded a part at a time (lib/windows): the list shows every item's place */
  list?: SparseList<Node>;
  loading: boolean;
  /** Further pages of a large folder are still loading in the background */
  loadingMore?: boolean;
  /** The items shown are about to be replaced by newer ones (a search refined as it is typed) */
  updating?: boolean;
  error?: Error | null;
  /** A part of a large folder couldn't be loaded (the list shows the rest), and how to try again */
  partError?: Error | null;
  onRetryPart?(): void;
  /** Current folder; when set, uploading and creating are possible */
  folderId?: string;
  hideHidden?: boolean;
  /** Single-user mode: what the folder holds that opens elsewhere (mounts and links), shown as shortcuts */
  shortcuts?: Shortcut[];
  /** Single-user mode: what the folder holds that isn't shown at all, said above the list */
  leftOut?: Pick<FolderShortcuts, "left_out" | "left_out_total">;
  onShowHiddenChange?(show: boolean): void;
  /** A smart folder shown (a saved search): a large one is selected in as a folder is, and nothing is made in it */
  smartFolder?: number;
  /** The space the folder is in (not when it was reached through a share) */
  spaceId?: string;
  /** A folder space: nothing can be changed from the web yet */
  readOnly?: boolean;
  /** Whom the space lets make share links */
  linkMakers?: LinkMakers;
  crumbs: Crumb[];
  path?: string;
  upTo?: string | null;
  showLocation?: boolean;
  /** Show the uploader column (shared directories) */
  showOwner?: boolean;
  /** One more text column after the size (list view), e.g. where a search found each item */
  extraColumn?: FileListProps["extraColumn"];
  /** Where a file opens (`/view/<id>` when left out): search results add the words found inside it */
  fileLink?(n: Item): string;
  emptyHint?: string;
  sort?: { key: SortKey; order: SortOrder };
  /** Column header clicked: toggle sorting */
  onSort?(key: SortKey): void;
  /** "Sort" menu: set the sort order directly */
  onSortChange?(sort: { key: SortKey; order: SortOrder }): void;
  /** Address bar icon */
  icon?: LucideIcon;
  /** Role in the current folder */
  role?: Role;
  /** Current folder node (shown in the details pane when nothing is selected) */
  folder?: Node;
  /**
   * A folder's page: the folders from the top of its location down to it, which the Columns view shows a column each
   * of (null while the folder loads). Lists that aren't a folder's leave it out.
   */
  trail?: Trail | null;
  empty?: ReactNode;
}

export function Explorer(p: ExplorerProps) {
  const s = useExplorerState(p);
  const a = useExplorerActions(p, s);
  const { newItems, menuItems } = explorerMenus(p, s, a);
  const toolbar = s.kit.toolbar(p, s, a, newItems);
  const {
    caps,
    tabs,
    clip,
    fileInput,
    dirInput,
    canUpload,
    selectedNodes,
    view,
    setView,
    selected,
    setSelected,
    anchor,
    setAnchor,
    dragging,
    showCheckboxes,
    detailsOpen,
    setDetailsOpen,
    dialog,
    setDialog,
  } = s;
  const { open, dropInto, uploadInto, dragProps } = a;
  // Hold the left button and drag on empty space to marquee-select (disabled while renaming); the list gives its row geometry
  const measure = useRef<MeasureHits>(null);
  /** What had the focus when the context menu opened */
  const menuFrom = useRef<HTMLElement | null>(null);
  const marquee = useMarquee({ selected, onSelect: setSelected, enabled: !p.loading && dialog?.t !== "rename", measure });
  // Phones: a bar with the selected items' actions takes the place of the context menu on a long press
  const phone = useMediaQuery("(max-width: 47.99rem)");
  const dimmed = useMemo(() => (clip?.mode === "cut" ? new Set(clip.ids) : undefined), [clip]);
  const clipCount = clip ? (clip.count ?? clip.ids.length) : 0;
  const listProps: FileListProps = {
    items: s.shown,
    onShow: s.onShow,
    tree: s.listTree,
    view,
    source: privateSource,
    selected,
    span: s.span,
    anchor,
    onSelect: (next, at, span) => {
      s.choose(next, span);
      if (at !== undefined) setAnchor(at);
    },
    onSelectAll: s.selectAll,
    onOpen: open,
    onOpenInNewTab: (n) => tabs.open(n.shortcut ? shortcutLink(n.shortcut) : n.kind === "folder" ? `/files/${n.id}` : (p.fileLink?.(n) ?? `/view/${n.id}`), { reuse: n.kind === "file" }),
    sort: p.sort,
    onSort: p.onSort,
    groupBy: s.groupBy,
    groupReversed: s.groupReversed,
    showLocation: p.showLocation,
    showOwner: p.showOwner,
    extraColumn: p.extraColumn,
    showCheckboxes,
    touchMenu: !phone,
    dimmed,
    measureRef: measure,
    navRef: s.listNav,
    onDropInto: caps.add && p.folderId ? dropInto : undefined,
    onUploadInto: s.canUpload ? uploadInto : undefined,
    renamingId: dialog?.t === "rename" ? dialog.node.id : null,
    onRename: a.renameItem,
    onRenameDone: a.renameDone,
    onClickRename: s.kit.clickToRename && caps.write ? (n) => !n.shortcut && setDialog({ t: "rename", node: n }) : undefined,
  };
  const footer = (
    <>
      {/* Not "0 items" while the folder loads */}
      <span>
        {p.loading ? t("Loading…") : t("{n} item|{n} items", { n: s.total })}
        {p.loadingMore && ` · ${t("Loading more items…")}`}
        {p.updating && ` · ${t("Updating…")}`}
      </span>
      {p.partError && (
        <span className="border-l pl-3 text-destructive">
          {t("Some items couldn't be loaded.")}
          <button type="button" className="ml-1.5 underline hover:text-foreground" onClick={p.onRetryPart}>
            {t("Retry")}
          </button>
        </span>
      )}
      {s.count > 0 && (
        <span className="border-l pl-3">
          {t("{n} item selected|{n} items selected", { n: s.count })}
          {/* The size of a span isn't known here: only what is loaded */}
          {!s.span && selectedNodes.some((n) => n.kind === "file") && `  ${formatBytes(selectedNodes.reduce((s, n) => s + n.size, 0))}`}
        </span>
      )}
      {clip && (
        <span className="border-l pl-3">
          {clip.mode === "cut" ? t("Clipboard: {n} item cut|Clipboard: {n} items cut", { n: clipCount }) : t("Clipboard: {n} item copied|Clipboard: {n} items copied", { n: clipCount })}
          <button type="button" className="ml-1.5 underline hover:text-foreground" onClick={() => setClipboard(null)}>
            {t("Clear")}
          </button>
        </span>
      )}
    </>
  );

  // What the folder holds that isn't shown (single-user mode), less the hidden files when they are hidden
  const leftOut = leftOutShown(p.leftOut, p.hideHidden);
  const empty = p.empty ?? (
    <div className="flex min-h-52 flex-col items-center justify-center gap-2 py-10 text-muted-foreground">
      <FolderOpenIcon className="size-9 stroke-[1.4]" />
      <p>{p.hideHidden || leftOut.total > 0 ? t("No items to display.") : t("No files here yet")}</p>
      {/* Phones can't drag files in */}
      {canUpload && <p className="text-xs">{phone ? t("Use New › Upload files to add some.") : t("Drag files or folders here to upload them.")}</p>}
      {p.offline && <p className="text-xs">{t("Storage service offline. You can't upload right now.")}</p>}
      {p.emptyHint && <p className="text-xs">{p.emptyHint}</p>}
    </div>
  );
  /** A view only the style has (the Mac style's Gallery), in place of the file list */
  const OwnView = s.kit.ownViews?.[view];

  // The views with a button of their own in the status bar (the style's)
  const footerRight = (
    <span className="flex items-center gap-0.5">
      {s.kit.statusViews
        .flatMap((id) => s.kit.views().filter((v) => v.id === id))
        .map(({ id, Icon, label }) => (
          <Button key={id} variant={view === id ? "secondary" : "ghost"} aria-pressed={view === id} size="icon-xs" aria-label={label} title={label} onClick={() => setView(id)}>
            <Icon />
          </Button>
        ))}
    </span>
  );

  return (
    <Frame
      toolbar={toolbar}
      crumbs={p.crumbs}
      icon={p.icon}
      path={p.path}
      upTo={p.upTo}
      activeFolder={p.folderId}
      space={p.spaceId}
      searchPlaceholder={p.searchPlaceholder}
      footer={footer}
      footerRight={footerRight}
      keys
    >
      {p.notice}
      {s.shortcutBar.length > 0 && !p.loading && <ShortcutBar items={s.shortcutBar} onOpen={open} onOpenInNewTab={(n) => listProps.onOpenInNewTab?.(n)} />}
      {leftOut.total > 0 && !p.loading && <LeftOutNote {...leftOut} />}
      <div className="relative flex min-h-0 flex-1">
        <ContextMenu
          onOpenChange={(open) => {
            if (open) menuFrom.current = document.activeElement as HTMLElement | null;
          }}
        >
          <ContextMenuTrigger
            ref={s.area}
            data-explorer-area
            aria-busy={p.loading || p.updating || undefined}
            className="relative min-h-0 flex-1 overflow-auto outline-none"
            onContextMenuCapture={(e) => {
              // The column headers have their own menu, which leaves the selection alone, as does what shows the item
              // selected (the Gallery view's preview)
              if (!(e.target as HTMLElement).closest("[data-node-id], thead, [data-keeps-selection]")) setSelected(new Set());
            }}
            onClick={(e) => {
              if (!(e.target as HTMLElement).closest("[data-node-id], [data-keeps-selection]")) setSelected(new Set());
            }}
            {...dragProps}
            {...marquee.containerProps}
          >
            <MarqueeBox store={marquee.box} />
            {view === "columns" ? (
              // Shows its own columns loading, or that they couldn't be loaded
              <ColumnsView p={p} s={s} a={a} list={listProps} />
            ) : p.loading ? (
              <div className="grid gap-1.5 p-3">
                {Array.from({ length: 8 }, (_, i) => (
                  <Skeleton key={i} className="h-6 w-full" />
                ))}
              </div>
            ) : p.error ? (
              <ItemError error={p.error} kind="folder" onRetry={a.refresh} />
            ) : OwnView ? (
              <OwnView p={p} s={s} a={a} list={listProps} empty={empty} />
            ) : (
              <FileList {...listProps} empty={empty} />
            )}
            {dragging && (
              <div className="pointer-events-none absolute inset-2 z-20 flex items-center justify-center rounded-lg border-2 border-dashed border-brand bg-brand/10">
                <div className="flex flex-col items-center gap-2 rounded-lg bg-background px-6 py-4 text-sm shadow-lg">
                  <UploadCloudIcon className="size-8 text-brand" />
                  {t("Drop to upload to this folder")}
                </div>
              </div>
            )}
          </ContextMenuTrigger>
          {/* Closed, the focus goes back where it was, unless what was chosen took it: the rename box (a new folder's
              too, which may show as the menu goes) or a dialog */}
          <ContextMenuContent
            finalFocus={() => {
              if (document.querySelector("[data-rename-box], [role=dialog]")) return false;
              const from = menuFrom.current;
              return from?.isConnected && from !== document.body ? from : true;
            }}
          >
            {menuItems}
          </ContextMenuContent>
        </ContextMenu>
        {detailsOpen && (
          <DetailsPane
            selected={selectedNodes}
            count={s.span ? s.count : undefined}
            whole={s.whole && !s.span?.except.size && !selected.size}
            folder={p.folder}
            onClose={() => setDetailsOpen(false)}
          />
        )}
      </div>
      {phone && s.count > 0 && <SelectionBar s={s} a={a} menuItems={menuItems} />}

      <input
        ref={fileInput}
        type="file"
        multiple
        hidden
        onChange={(e) => {
          if (e.target.files?.length) void uploadFiles(filesFromInput(e.target.files), p.folderId!);
          e.target.value = "";
        }}
      />
      <input
        ref={dirInput}
        type="file"
        hidden
        // @ts-expect-error webkitdirectory isn't in the standard types
        webkitdirectory=""
        onChange={(e) => {
          if (e.target.files?.length) void uploadFiles(filesFromInput(e.target.files), p.folderId!);
          e.target.value = "";
        }}
      />

      <ExplorerDialogs p={p} s={s} a={a} />
      {s.kit.Extras && <s.kit.Extras p={p} s={s} a={a} />}
    </Frame>
  );
}
