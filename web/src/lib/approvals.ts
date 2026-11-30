import { t } from "@/lib/i18n";

/** What an approval asks for, in the interface's language: the operations of the approval level (the server's
 * operations/list.rs); another one is shown with the server's own summary */
export function approvalWhat(operation: string | undefined, summary: string | undefined): string {
  switch (operation) {
    case "trash.delete":
      return t("Delete items in the trash for good");
    case "trash.empty":
      return t("Empty the trash");
    default:
      return summary ?? operation ?? "";
  }
}
