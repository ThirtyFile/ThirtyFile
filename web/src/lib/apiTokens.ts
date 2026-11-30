import type { ApiPermission } from "@/api/types";
import { t } from "@/lib/i18n";

interface TokenChoice {
  label: string;
  permissions: ApiPermission[];
  /** For administrators only */
  admin?: boolean;
}

/** What an API token may be given, each step with the ones before it. `admin` ones are offered to administrators only:
 * such a token lasts at most 90 days, can't be limited to a folder, and stops when the account is no longer one */
export const TOKEN_ACCESS: Record<"read" | "write" | "trash" | "purge" | "share" | "viewAdmin" | "administer", TokenChoice> = {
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
  viewAdmin: {
    label: t("View administration: read the Control panel"),
    permissions: ["files.read", "admin.read"] as ApiPermission[],
    admin: true,
  },
  administer: {
    label: t("Administer: change the Control panel, most of it after your approval"),
    permissions: ["files.read", "admin.read", "admin.users", "admin.spaces", "admin.storage", "admin.settings"] as ApiPermission[],
    admin: true,
  },
};

export type TokenAccess = keyof typeof TOKEN_ACCESS;

/** The longest an API token for administration lasts, in days */
export const ADMIN_TOKEN_DAYS = 90;

/** A token's permissions, in words */
export function apiTokenAccess(permissions: ApiPermission[]): string {
  if (permissions.some((p) => p.startsWith("admin.") && p !== "admin.read")) return TOKEN_ACCESS.administer.label;
  if (permissions.includes("admin.read")) return TOKEN_ACCESS.viewAdmin.label;
  if (permissions.includes("shares.manage") || permissions.includes("access.manage")) return TOKEN_ACCESS.share.label;
  if (permissions.includes("files.purge")) return TOKEN_ACCESS.purge.label;
  if (permissions.includes("files.trash")) return TOKEN_ACCESS.trash.label;
  return TOKEN_ACCESS[permissions.includes("files.write") ? "write" : "read"].label;
}
