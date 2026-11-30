import type { ApiPermission } from "@/api/types";
import { t } from "@/lib/i18n";

/** What an API token may be given, each step with the ones before it */
export const TOKEN_ACCESS = {
  read: { label: t("Read files only"), permissions: ["files.read"] as ApiPermission[] },
  write: { label: t("Read and change files"), permissions: ["files.read", "files.write"] as ApiPermission[] },
  trash: { label: t("Read, change, and move to the trash and back"), permissions: ["files.read", "files.write", "files.trash"] as ApiPermission[] },
  purge: {
    label: t("Also delete for good, after your approval"),
    permissions: ["files.read", "files.write", "files.trash", "files.purge"] as ApiPermission[],
  },
  share: {
    label: t("Organise and share: links and access after your approval"),
    permissions: ["files.read", "files.write", "files.trash", "shares.read", "shares.manage", "access.manage"] as ApiPermission[],
  },
};

export type TokenAccess = keyof typeof TOKEN_ACCESS;

/** A token's permissions, in words */
export function apiTokenAccess(permissions: ApiPermission[]): string {
  if (permissions.includes("shares.manage") || permissions.includes("access.manage")) return TOKEN_ACCESS.share.label;
  if (permissions.includes("files.purge")) return TOKEN_ACCESS.purge.label;
  if (permissions.includes("files.trash")) return TOKEN_ACCESS.trash.label;
  return TOKEN_ACCESS[permissions.includes("files.write") ? "write" : "read"].label;
}
