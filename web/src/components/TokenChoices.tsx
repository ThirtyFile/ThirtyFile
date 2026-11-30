import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { FolderIcon, XIcon } from "lucide-react";
import { api, type ApiPermission } from "@/api";
import { keys } from "@/api/queryKeys";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { NativeSelect } from "@/components/ui/native-select";
import { FolderPickerDialog } from "@/components/FolderPickerDialog";
import { ADMIN_TOKEN_DAYS, TOKEN_ACCESS, type TokenAccess } from "@/lib/apiTokens";
import { homeFolder } from "@/lib/home";
import { t } from "@/lib/i18n";
import { useMe } from "@/lib/session";

/** Expiry choices, in days: every API token ends */
const EXPIRY = [7, 30, 90, 365];

/** What a new API token may do, in which folder and for how long: under API tokens, and when a command line signs in
 * through the browser (`/device`). `idPrefix` keeps the ids of the fields apart. */
export function useTokenChoices(idPrefix: string) {
  const me = useMe();
  const [access, setAccess] = useState<TokenAccess>("read");
  const [days, setDays] = useState(30);
  /** The folder the token is limited to; null for the whole account */
  const [folder, setFolder] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const folderInfo = useQuery({ queryKey: keys.node(folder), queryFn: () => api.node(folder!), enabled: !!folder });
  /** Administration is offered to administrators only; such a token reaches the whole server for at most 90 days */
  const offered = Object.entries(TOKEN_ACCESS).filter(([, choice]) => !choice.admin || (me.role === "admin" && !me.guest));
  const admin = !!TOKEN_ACCESS[access].admin;
  const expiry = admin ? EXPIRY.filter((d) => d <= ADMIN_TOKEN_DAYS) : EXPIRY;

  const values: { permissions: ApiPermission[]; expires_days: number; folder_id?: string } = {
    permissions: TOKEN_ACCESS[access].permissions,
    expires_days: admin ? Math.min(days, ADMIN_TOKEN_DAYS) : days,
    ...(folder && !admin ? { folder_id: folder } : {}),
  };

  const accessField = (
    <div className="grid gap-1.5">
      <Label htmlFor={`${idPrefix}-access`}>{t("Access")}</Label>
      <NativeSelect id={`${idPrefix}-access`} size="lg" value={access} onChange={(e) => setAccess(e.target.value as TokenAccess)}>
        {offered.map(([value, choice]) => (
          <option key={value} value={value}>
            {choice.label}
          </option>
        ))}
      </NativeSelect>
    </div>
  );

  const folderField = admin ? (
    <p className="text-xs text-muted-foreground">
      {t("A token for administration reaches the whole server, lasts at most 90 days, and stops working if your account is no longer an administrator.")}
    </p>
  ) : (
    <div className="grid gap-1.5">
      <Label id={`${idPrefix}-folder-label`}>{t("Folder")}</Label>
      <div className="flex items-center gap-2" aria-labelledby={`${idPrefix}-folder-label`}>
        <Button type="button" variant="outline" className="min-w-0 flex-1 justify-start" onClick={() => setPicking(true)}>
          <FolderIcon />
          <span className="truncate">{folder ? (folderInfo.data?.node.name ?? "…") : t("Whole account")}</span>
        </Button>
        {folder && (
          <Button type="button" variant="ghost" size="icon" onClick={() => setFolder(null)} title={t("Whole account")} aria-label={t("Whole account")}>
            <XIcon />
          </Button>
        )}
      </div>
      <p className="text-xs text-muted-foreground">
        {folder
          ? t("The token reaches only this folder and what is in it, and can't rename, move or delete the folder itself.")
          : t("Limit the token to one folder: it then can't see or change anything outside it.")}
      </p>
    </div>
  );

  const expiryField = (
    <div className="grid gap-1.5">
      <Label htmlFor={`${idPrefix}-expiry`}>{t("Expires")}</Label>
      <NativeSelect id={`${idPrefix}-expiry`} size="lg" value={values.expires_days} onChange={(e) => setDays(Number(e.target.value))}>
        {expiry.map((d) => (
          <option key={d} value={d}>
            {t("In {n} day|In {n} days", { n: d })}
          </option>
        ))}
      </NativeSelect>
    </div>
  );

  /** The folder picker, rendered inside the dialog or page so that it opens on top */
  const picker = picking && (
    <FolderPickerDialog
      title={t("Limit the API token to a folder")}
      confirmText={t("Choose this folder")}
      startId={folder ?? homeFolder(me, undefined) ?? null}
      excludeIds={new Set()}
      onClose={() => setPicking(false)}
      onPick={async (id) => {
        setFolder(id);
        setPicking(false);
      }}
    />
  );

  return { values, clear: () => setFolder(null), accessField, folderField, expiryField, picker };
}
