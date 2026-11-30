import { t } from "@/lib/i18n";

/** What an approval asks for, in the interface's language: the operations of the approval level (the server's
 * operations/list.rs); another one is shown with the server's own summary */
export function approvalWhat(operation: string | undefined, summary: string | undefined): string {
  switch (operation) {
    case "trash.delete":
      return t("Delete items in the trash for good");
    case "trash.empty":
      return t("Empty the trash");
    case "shares.create":
      return t("Make a share link");
    case "shares.update":
      return t("Change a share link");
    case "access.create":
      return t("Give a person or group access to an item");
    case "access.delete":
      return t("Take away access");
    case "access.restriction.update":
      return t("Restrict a folder, or lift the restriction");
    case "buckets.update":
      return t("Turn an S3 bucket on or off");
    case "buckets.delete":
      return t("Remove an S3 bucket");
    case "buckets.keys.revoke":
      return t("Turn an access key of an S3 bucket on or off");
    case "buckets.keys.delete":
      return t("Remove an access key of an S3 bucket");
    case "ftp-folders.update":
      return t("Change an FTP receive folder");
    case "ftp-folders.delete":
      return t("Remove an FTP receive folder");
    case "backups.snapshots.browse":
      return t("See what a folder held in a backup");
    case "storage.objects.list":
      return t("See the objects kept on a storage location");
    default:
      return summary ?? operation ?? "";
  }
}
