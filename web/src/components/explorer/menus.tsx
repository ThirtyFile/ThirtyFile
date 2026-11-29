/**
 * Context menu: item actions when items are selected; new, paste etc. when clicking empty space. The entries are made
 * here, the same in every style; the style arranges them (`menu` in components/style): the Windows style as Windows 11
 * does, with submenus on empty space and a row of icon buttons on items.
 */
import { Fragment, type ReactNode } from "react";
import {
  ClipboardPasteIcon,
  CopyIcon,
  DownloadIcon,
  FileArchiveIcon,
  FilesIcon,
  LayoutGridIcon,
  ScissorsIcon,
  SplitIcon,
  PackageOpenIcon,
  EyeIcon,
  FilePlusIcon,
  FolderInputIcon,
  FolderOpenIcon,
  FolderPlusIcon,
  FolderUpIcon,
  InfoIcon,
  PanelTopIcon,
  RefreshCwIcon,
  Share2Icon,
  StarIcon,
  StarOffIcon,
  UploadIcon,
  UsersRoundIcon,
  CloudOffIcon,
} from "lucide-react";
import { DropdownMenuItem, DropdownMenuSeparator } from "@/components/ui/dropdown-menu";
import type { ExplorerProps } from "../Explorer";
import type { ExplorerState } from "./state";
import type { ExplorerActions } from "./actions";
import { Kbd } from "./ui";
import { TagSubmenu } from "@/components/tags";
import { PublishBucketMenu } from "@/components/S3Buckets";
import { FtpFolderMenu } from "@/components/FtpFolders";
import { t } from "@/lib/i18n";
import { isPdf, isZip } from "@/components/FileIcon";
import { shortcutLink } from "./types";

/** The parts of a menu that have something in them, with a line between each */
export function sections(...parts: ReactNode[][]) {
  return parts
    .map((part) => part.filter(Boolean))
    .filter((part) => part.length)
    .map((part, i) => (
      <Fragment key={i}>
        {i > 0 && <DropdownMenuSeparator />}
        {part}
      </Fragment>
    ));
}

/** The entries of the explorer's menus, for the style to arrange (an entry that doesn't apply here is `false` or null) */
export interface MenuEntries {
  p: ExplorerProps;
  s: ExplorerState;
  a: ExplorerActions;
  /** What the command bar's New menu holds */
  newItems: ReactNode;
  /** Said under New and Upload while the storage service is offline */
  offlineNote: ReactNode;
  // On items
  openItem: ReactNode;
  openInNewTab: ReactNode;
  openLocation: ReactNode;
  downloadItem: ReactNode;
  compressItem: ReactNode;
  extractItem: ReactNode;
  /** Page operations on PDFs: organize, extract and split one, combine several */
  pdfItems: ReactNode;
  shareWith: ReactNode;
  shareLink: ReactNode;
  publishBucket: ReactNode;
  favorite: ReactNode;
  /** "Tags ›": the person's own tags, put on the items or taken off */
  tags: ReactNode;
  moveTo: ReactNode;
  copyTo: ReactNode;
  itemProperties: ReactNode;
  rename(): void;
  remove(): void;
  // On empty space
  pasteItem: ReactNode;
  refreshItem(key: string): ReactNode;
  properties: ReactNode;
}

/**
 * Commands on the items selected as the styles' toolbars show them: always there, disabled when they don't apply, with
 * the labels and rules of the context menu's entries (one place to change them for every style)
 */
export function toolbarCommands(p: ExplorerProps, s: ExplorerState, a: ExplorerActions) {
  const { caps, single, allFavorite, setDialog } = s;
  const none = s.count === 0;
  return {
    download: (
      <DropdownMenuItem key="download" disabled={none} onClick={() => a.download(s.picked)}>
        <DownloadIcon /> {s.count > 1 || single?.kind === "folder" ? t("Download (ZIP)") : t("Download")}
      </DropdownMenuItem>
    ),
    favorite: (
      <DropdownMenuItem key="favorite" disabled={none} onClick={a.toggleFavorite}>
        {allFavorite ? <StarOffIcon /> : <StarIcon />} {allFavorite ? t("Remove from favorites") : t("Add to favorites")}
      </DropdownMenuItem>
    ),
    moveTo: (
      <DropdownMenuItem key="move" disabled={none || !caps.write} onClick={() => setDialog({ t: "move", picked: s.picked })}>
        <FolderInputIcon /> {t("Move to…")}
      </DropdownMenuItem>
    ),
    copyTo: (
      <DropdownMenuItem key="copy" disabled={none} onClick={() => setDialog({ t: "copy", picked: s.picked })}>
        <CopyIcon /> {t("Copy to…")}
      </DropdownMenuItem>
    ),
    /** Who has access to the folder shown (the space's members at its top); not in lists of several places */
    access: p.folderId && !s.me.single_user && (
      <DropdownMenuItem key="access-folder" onClick={() => setDialog({ t: "access", nodeId: p.folderId! })}>
        <UsersRoundIcon /> {p.folder?.parent_id ? t("Access to this folder") : t("Space members")}
      </DropdownMenuItem>
    ),
  };
}

export function explorerMenus(p: ExplorerProps, s: ExplorerState, a: ExplorerActions) {
  const { caps, navigate, tabs, fileInput, dirInput, canCreate, canUpload, single, allFavorite, setDialog, setDetailsOpen } = s;
  const { refresh, open, download, compress, extract, toggleFavorite, canPaste, paste, createNew } = a;
  const k = s.kit.keys;
  const offlineNote = canCreate && p.offline && (
    <p key="offline" className="flex items-start gap-1.5 px-2 pt-1 pb-1.5 text-[11px] leading-snug text-muted-foreground">
      <CloudOffIcon className="mt-px size-3.5 shrink-0" /> {t("Storage service offline. You can't upload or create files right now.")}
    </p>
  );
  // The command bar's New menu
  const newItems = (
    <>
      <DropdownMenuItem disabled={!canCreate} onClick={() => createNew("folder")}>
        <FolderPlusIcon /> {t("New folder")} <Kbd>{k.newFolder[0]}</Kbd>
      </DropdownMenuItem>
      <DropdownMenuItem disabled={!canUpload} onClick={() => createNew("file")}>
        <FilePlusIcon /> {t("New text document")}
      </DropdownMenuItem>
      <DropdownMenuSeparator />
      <DropdownMenuItem disabled={!canUpload} onClick={() => fileInput.current?.click()}>
        <UploadIcon /> {t("Upload files")}
      </DropdownMenuItem>
      <DropdownMenuItem disabled={!canUpload} onClick={() => dirInput.current?.click()}>
        <FolderUpIcon /> {t("Upload folder")}
      </DropdownMenuItem>
      {offlineNote}
    </>
  );

  // Items that work on what is selected
  const openItem = single && (
    <DropdownMenuItem key="open" onClick={() => open(single)}>
      {single.kind === "folder" ? <FolderOpenIcon /> : <EyeIcon />} {t("Open")}
    </DropdownMenuItem>
  );
  const openInNewTab = single?.kind === "folder" && (
    <DropdownMenuItem key="tab" onClick={() => tabs.open(`/files/${single.id}`)}>
      <PanelTopIcon /> {t("Open in new tab")}
    </DropdownMenuItem>
  );
  const openLocation = single?.location !== undefined && (
    <DropdownMenuItem key="location" onClick={() => navigate(`/files/${single.parent_id}`)}>
      <FolderOpenIcon /> {t("Open file location")}
    </DropdownMenuItem>
  );
  const downloadItem = (
    <DropdownMenuItem key="download" onClick={() => download(s.picked)}>
      <DownloadIcon /> {s.count > 1 || single?.kind === "folder" ? t("Download (ZIP)") : t("Download")}
    </DropdownMenuItem>
  );
  // Made next to the items, so only where new files can be added (not in search results or other lists)
  const compressItem = canUpload && (
    <DropdownMenuItem key="compress" onClick={() => compress(s.picked)}>
      <FileArchiveIcon /> {t("Compress to ZIP file")}
    </DropdownMenuItem>
  );
  const extractItem = canUpload && single && isZip(single) && (
    <DropdownMenuItem key="extract" onClick={() => extract(single)}>
      <PackageOpenIcon /> {t("Extract all")}
    </DropdownMenuItem>
  );
  // New files are made next to the PDF, so only where files can be added; a new version of the PDF itself needs more
  // (the dialog offers it when it is allowed)
  const pdfItems = canUpload && single && isPdf(single) && (
    <Fragment key="pdf">
      <DropdownMenuItem onClick={() => setDialog({ t: "pdf-organize", node: single })}>
        <LayoutGridIcon /> {t("Organize pages…")}
      </DropdownMenuItem>
      <DropdownMenuItem onClick={() => setDialog({ t: "pdf-extract", node: single })}>
        <ScissorsIcon /> {t("Extract pages…")}
      </DropdownMenuItem>
      <DropdownMenuItem onClick={() => setDialog({ t: "pdf-split", node: single })}>
        <SplitIcon /> {t("Split PDF…")}
      </DropdownMenuItem>
    </Fragment>
  );
  const combine = canUpload && s.count > 1 && s.selectedNodes.length === s.count && s.selectedNodes.every(isPdf);
  const combineItem = combine && (
    <DropdownMenuItem key="combine" onClick={() => setDialog({ t: "pdf-combine", nodes: s.selectedNodes })}>
      <FilesIcon /> {t("Combine PDFs…")}
    </DropdownMenuItem>
  );
  const shareWith = single && !s.me.single_user && (
    <DropdownMenuItem key="access" onClick={() => setDialog({ t: "access", nodeId: single.id })}>
      <UsersRoundIcon /> {t("Share with…")}
    </DropdownMenuItem>
  );
  const shareLink = single && caps.share && (
    <DropdownMenuItem key="link" onClick={() => setDialog({ t: "share", node: single })}>
      <Share2Icon /> {t("Create share link")}
    </DropdownMenuItem>
  );
  // Only while S3 or FTP is on: otherwise a right-click on a folder doesn't ask about it
  const publishBucket = single?.kind === "folder" && (s.me.s3_enabled || s.me.ftp_enabled) && (
    <Fragment key="publish">
      {s.me.s3_enabled && <PublishBucketMenu nodeId={single.id} onPublish={() => setDialog({ t: "s3", nodeId: single.id })} />}
      {s.me.ftp_enabled && <FtpFolderMenu nodeId={single.id} onPublish={() => setDialog({ t: "ftp", nodeId: single.id })} />}
    </Fragment>
  );
  const favorite = (
    <DropdownMenuItem key="favorite" onClick={toggleFavorite}>
      {allFavorite ? <StarOffIcon /> : <StarIcon />} {allFavorite ? t("Remove from favorites") : t("Add to favorites")}
    </DropdownMenuItem>
  );
  const tags = <TagSubmenu key="tags" nodes={s.selectedNodes} picked={s.picked} />;
  const moveTo = caps.write && (
    <DropdownMenuItem key="move" onClick={() => setDialog({ t: "move", picked: s.picked })}>
      <FolderInputIcon /> {t("Move to…")}
    </DropdownMenuItem>
  );
  // Reading what is copied is enough here; the folder it goes to is checked when it is chosen
  const copyTo = (
    <DropdownMenuItem key="copy" onClick={() => setDialog({ t: "copy", picked: s.picked })}>
      <CopyIcon /> {t("Copy to…")}
    </DropdownMenuItem>
  );
  const itemProperties = (
    <DropdownMenuItem key="properties" onClick={() => setDetailsOpen(true)}>
      <InfoIcon /> {t("Properties")} <Kbd>{k.details[0]}</Kbd>
    </DropdownMenuItem>
  );
  const { rename } = a;
  const remove = () => setDialog({ t: "trash", picked: s.picked });

  // Items for empty space
  const pasteItem = canCreate && (
    <DropdownMenuItem key="paste" disabled={!canPaste} onClick={paste}>
      <ClipboardPasteIcon /> {t("Paste")} <Kbd>{k.paste[0]}</Kbd>
    </DropdownMenuItem>
  );
  const refreshItem = (key: string) => (
    <DropdownMenuItem key={key} onClick={refresh}>
      <RefreshCwIcon /> {t("Refresh")} <Kbd>{k.refresh[0]}</Kbd>
    </DropdownMenuItem>
  );
  const properties = (
    <DropdownMenuItem key="properties" onClick={() => setDetailsOpen(true)}>
      <InfoIcon /> {t("Properties")}
    </DropdownMenuItem>
  );

  // A shortcut only opens what it leads to (explorer/types)
  const sc = s.shortcut;
  const shortcutMenu = sc && (
    <>
      <DropdownMenuItem key="open" onClick={() => open(sc)}>
        {sc.kind === "folder" ? <FolderOpenIcon /> : <EyeIcon />} {t("Open")}
      </DropdownMenuItem>
      <DropdownMenuItem key="tab" onClick={() => sc.shortcut && tabs.open(shortcutLink(sc.shortcut), { reuse: sc.kind === "file" })}>
        <PanelTopIcon /> {t("Open in new tab")}
      </DropdownMenuItem>
    </>
  );
  const menuItems =
    shortcutMenu ||
    s.kit.menu({
      p,
      s,
      a,
      newItems,
      offlineNote,
      openItem,
      openInNewTab,
      openLocation,
      downloadItem,
      compressItem,
      extractItem,
      pdfItems: pdfItems || combineItem,
      shareWith,
      shareLink,
      publishBucket,
      favorite,
      tags,
      moveTo,
      copyTo,
      itemProperties,
      rename,
      remove,
      pasteItem,
      refreshItem,
      properties,
    });
  return { newItems, menuItems };
}
