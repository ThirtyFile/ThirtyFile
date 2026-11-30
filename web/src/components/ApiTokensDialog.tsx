import { useState, type FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, CopyIcon, FolderIcon, Loader2Icon, PlusIcon, Trash2Icon, XIcon } from "lucide-react";
import { toast } from "sonner";
import { api, type ApiToken } from "@/api";
import { keys } from "@/api/queryKeys";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { SecretInput } from "@/components/SecretField";
import { Label } from "@/components/ui/label";
import { ErrorText } from "@/components/dialogs";
import { useConfirmIdentity } from "@/components/ConfirmIdentity";
import { apiTokenAccess, TOKEN_ACCESS, type TokenAccess } from "@/lib/apiTokens";
import { copyAndSay, formatDate, formatDateTime } from "@/lib/utils";
import { t } from "@/lib/i18n";
import { NativeSelect } from "@/components/ui/native-select";
import { FolderPickerDialog } from "@/components/FolderPickerDialog";
import { homeFolder } from "@/lib/home";
import { shownPath } from "@/lib/paths";
import { useMe } from "@/lib/session";

/** Expiry choices, in days: every API token ends */
const EXPIRY = [7, 30, 90, 365];

/** Where a token reaches: its folder, when it is limited to one */
function reach(p: ApiToken) {
  if (!p.folder_id) return null;
  return p.folder_path.length ? t("Only in {path}", { path: shownPath(p.folder_path).join(" › ") }) : t("Its folder is gone: it no longer works");
}

function describe(p: ApiToken) {
  const parts = [
    t("Created {date}", { date: formatDate(p.created_at) }),
    p.expires_at * 1000 < Date.now() ? t("Expired {date}", { date: formatDate(p.expires_at) }) : t("Expires {date}", { date: formatDate(p.expires_at) }),
    p.last_used_at ? t("Last used {time} from {ip}", { time: formatDateTime(p.last_used_at), ip: p.last_ip || "—" }) : t("Never used"),
  ];
  return parts.join(" · ");
}

/** Account menu › API tokens: credentials for programs and agents that call the API (shown once when created) */
export function ApiTokensDialog({ onClose }: { onClose(): void }) {
  const qc = useQueryClient();
  const q = useQuery({ queryKey: keys.apiTokens(), queryFn: api.apiTokens });
  // Making one asks for the password again, as an app password does
  const identity = useConfirmIdentity("at");
  const [name, setName] = useState("");
  const [access, setAccess] = useState<TokenAccess>("read");
  const [days, setDays] = useState(30);
  const me = useMe();
  /** The folder the new token is limited to; null for the whole account */
  const [folder, setFolder] = useState<string | null>(null);
  const [picking, setPicking] = useState(false);
  const folderInfo = useQuery({ queryKey: keys.node(folder), queryFn: () => api.node(folder!), enabled: !!folder });
  /** The token just created: shown until the dialog closes */
  const [created, setCreated] = useState<{ name: string; token: string } | null>(null);

  const create = useMutation({
    // The new token is in the answer: kept no longer than the dialog shows it
    gcTime: 0,
    mutationFn: () =>
      api.createApiToken({ name: name.trim(), permissions: TOKEN_ACCESS[access].permissions, expires_days: days, ...(folder ? { folder_id: folder } : {}), ...identity.values }),
    onSuccess: (r) => {
      setCreated({ name: r.api_token.name, token: r.token });
      setName("");
      setFolder(null);
      identity.clear();
      void qc.invalidateQueries({ queryKey: keys.notifications() });
      void qc.invalidateQueries({ queryKey: keys.apiTokens() });
    },
  });
  const remove = useMutation({
    mutationFn: (p: ApiToken) => api.deleteApiToken(p.id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: keys.apiTokens() });
      toast.success(t("API token removed"));
    },
    onError: (e) => toast.error(e.message),
  });
  const ready = !!name.trim() && identity.ready;
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (ready && !create.isPending) create.mutate();
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{t("API tokens")}</DialogTitle>
          <DialogDescription>
            {t(
              "For programs and AI agents that use the API. Each token can only do what you choose here, always ends, and can't delete anything for good, share, change your account or administer. WebDAV and SFTP take app passwords instead.",
            )}
          </DialogDescription>
        </DialogHeader>

        {created ? (
          <div className="grid gap-2 rounded-lg border border-brand/40 bg-brand/5 p-3">
            <div className="text-sm font-medium">{t('API token "{name}" created', { name: created.name })}</div>
            <p className="text-xs text-muted-foreground">{t("Copy it now. It won't be shown again.")}</p>
            <div className="flex gap-2">
              <SecretInput readOnly value={created.token} className="font-mono text-xs" aria-label={t("API token")} revealLabel={t("Show API token")} autoComplete="off" />
              <Button type="button" variant="outline" onClick={() => copyAndSay(created.token)} title={t("Copy")} aria-label={t("Copy")}>
                <CopyIcon />
              </Button>
            </div>
            <p className="text-xs text-muted-foreground">
              {t('Send it as the header "Authorization: Bearer <API token>". The address {address} describes what it can call.', {
                address: `${window.location.origin}/api/spec`,
              })}
            </p>
            <div className="flex justify-end">
              <Button type="button" size="sm" variant="outline" onClick={() => setCreated(null)}>
                {t("Done")}
              </Button>
            </div>
          </div>
        ) : (
          <form onSubmit={submit} className="grid gap-2 rounded-lg border p-3">
            <div className="grid gap-1.5">
              <Label htmlFor="at-name">{t("Name")}</Label>
              <Input id="at-name" value={name} maxLength={60} placeholder={t("For example: Report assistant")} onChange={(e) => setName(e.target.value)} autoComplete="off" />
            </div>
            {identity.fields(t("For your security, API tokens can only be created within 10 minutes of signing in."), create.error, "at-error")}
            <div className="grid gap-1.5">
              <Label htmlFor="at-access">{t("Access")}</Label>
              <NativeSelect id="at-access" size="lg" value={access} onChange={(e) => setAccess(e.target.value as TokenAccess)}>
                {Object.entries(TOKEN_ACCESS).map(([value, choice]) => (
                  <option key={value} value={value}>
                    {choice.label}
                  </option>
                ))}
              </NativeSelect>
            </div>
            <div className="grid gap-1.5">
              <Label id="at-folder-label">{t("Folder")}</Label>
              <div className="flex items-center gap-2" aria-labelledby="at-folder-label">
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
            <div className="flex flex-wrap items-end gap-2">
              <div className="grid gap-1.5">
                <Label htmlFor="at-expiry">{t("Expires")}</Label>
                <NativeSelect id="at-expiry" size="lg" value={days} onChange={(e) => setDays(Number(e.target.value))}>
                  {EXPIRY.map((d) => (
                    <option key={d} value={d}>
                      {t("In {n} day|In {n} days", { n: d })}
                    </option>
                  ))}
                </NativeSelect>
              </div>
              <Button type="submit" className="ml-auto" disabled={!ready || create.isPending}>
                {create.isPending ? <Loader2Icon className="animate-spin" /> : <PlusIcon />}
                {t("Create")}
              </Button>
            </div>
            <ErrorText id="at-error">{create.error?.message}</ErrorText>
          </form>
        )}

        {q.isLoading ? (
          <Loader2Icon className="mx-auto size-5 animate-spin text-muted-foreground" />
        ) : !q.data?.length ? (
          <p className="text-sm text-muted-foreground">{t("You have no API tokens.")}</p>
        ) : (
          <div className="max-h-[40vh] divide-y overflow-y-auto rounded-lg border">
            {q.data.map((p) => (
              <div key={p.id} className="flex items-center gap-3 px-3 py-2.5">
                <BotIcon className="size-5 shrink-0 text-muted-foreground" />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 text-sm">
                    <span className="truncate">{p.name}</span>
                    <Badge variant="outline" className="h-4 px-1.5 text-[10px]">
                      {apiTokenAccess(p.permissions)}
                    </Badge>
                  </div>
                  {reach(p) && (
                    <div className="truncate text-xs text-muted-foreground" title={reach(p) ?? undefined}>
                      {reach(p)}
                    </div>
                  )}
                  <div className="truncate text-xs text-muted-foreground" title={describe(p)}>
                    {describe(p)}
                  </div>
                </div>
                <Button variant="ghost" size="sm" disabled={remove.isPending} onClick={() => remove.mutate(p)} title={t("Programs using it stop working right away")}>
                  <Trash2Icon /> {t("Remove")}
                </Button>
              </div>
            ))}
          </div>
        )}
        {picking && (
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
        )}
      </DialogContent>
    </Dialog>
  );
}
