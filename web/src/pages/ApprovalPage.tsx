import { type FormEvent } from "react";
import { useParams } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckCircle2Icon, FileIcon, FolderIcon, Loader2Icon, ShieldCheckIcon, XCircleIcon } from "lucide-react";
import { api, type Approval, type ApprovalDetails, type ApprovalSubject } from "@/api";
import { keys } from "@/api/queryKeys";
import { Frame } from "@/components/Frame";
import { Button } from "@/components/ui/button";
import { ErrorText } from "@/components/dialogs";
import { useConfirmIdentity } from "@/components/ConfirmIdentity";
import { t, tServer } from "@/lib/i18n";
import { formatBytes, formatDateTime } from "@/lib/utils";
import { approvalWhat } from "@/lib/approvals";
import { shownPath } from "@/lib/paths";

/** What an ended approval says */
function outcome(a: Approval): { ok: boolean; title: string; detail: string } {
  switch (a.stage) {
    case "done":
      return { ok: true, title: t("Approved and done"), detail: t("The API token gets the result.") };
    case "failed":
      return { ok: false, title: t("It didn't run"), detail: a.error ? tServer(a.error) : "" };
    case "refused":
      return { ok: false, title: t("Refused"), detail: t("Nothing was changed.") };
    case "expired":
      return { ok: false, title: t("This approval expired"), detail: t("Nothing was changed. The program can ask again.") };
    default:
      return { ok: true, title: t("Running…"), detail: "" };
  }
}

function Items({ a }: { a: ApprovalDetails }) {
  if (a.trash_items !== undefined)
    return <p className="text-sm">{t("Everything in the trash that you can delete: {n} item|Everything in the trash that you can delete: {n} items", { n: a.trash_items })}</p>;
  if (!a.items.length) return null;
  return (
    <ul className="grid max-h-64 gap-1 overflow-y-auto rounded-lg border p-2 text-sm">
      {a.items.map((i) => (
        <li key={i.id} className="flex items-start gap-2">
          {i.kind === "folder" ? <FolderIcon className="mt-0.5 size-4 shrink-0 text-muted-foreground" /> : <FileIcon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />}
          <div className="min-w-0">
            {/* Names are data: shown as text, never as anything to follow */}
            <div className="break-all">{shownPath(i.path).join(" › ")}</div>
            <div className="text-xs text-muted-foreground">
              {[i.in_trash ? t("In the trash") : "", i.kind === "folder" ? t("{files} files and {folders} folders inside", { files: i.files, folders: i.folders }) : "", formatBytes(i.bytes)]
                .filter(Boolean)
                .join(" · ")}
            </div>
          </div>
        </li>
      ))}
    </ul>
  );
}

/** What a kind of subject of the Control panel is called */
function subjectKind(kind: ApprovalSubject["kind"]): string {
  switch (kind) {
    case "account":
      return t("Account");
    case "group":
      return t("Group");
    case "space":
      return t("Space");
    case "storage":
      return t("Storage location");
    case "webhook":
      return t("File webhook");
    case "backup":
      return t("Backup");
    case "replica":
      return t("Replica");
  }
}

/** What of the Control panel it names (accounts, spaces, storage locations…), and what it sends */
function Subjects({ a }: { a: ApprovalDetails }) {
  const subjects = a.subjects ?? [];
  const p = a.parameters;
  const sends = !a.items.length && !!p && typeof p === "object" && !Array.isArray(p) && Object.keys(p).length > 0;
  if (!subjects.length && !sends) return null;
  return (
    <div className="grid gap-2 text-sm">
      {subjects.length > 0 && (
        <ul className="grid max-h-40 gap-1 overflow-y-auto rounded-lg border p-2">
          {subjects.map((s) => (
            <li key={`${s.kind}:${s.id}`} className="flex gap-2">
              <span className="shrink-0 text-muted-foreground">{subjectKind(s.kind)}</span>
              {/* Names are data: shown as text */}
              <span className="min-w-0 break-all">{s.name}</span>
            </li>
          ))}
        </ul>
      )}
      {sends && (
        <div className="grid gap-1">
          <p className="text-xs text-muted-foreground">{t("What it sends:")}</p>
          <pre className="max-h-48 overflow-auto rounded-lg border p-2 text-xs break-all whitespace-pre-wrap">{JSON.stringify(p, null, 2)}</pre>
        </div>
      )}
    </div>
  );
}

/**
 * `/approvals/:id`: what one of the person's API tokens asks for that can't be undone. They see exactly what it would
 * change and approve with their password, or refuse. Opened from the notification (in the app or by email).
 */
export function ApprovalPage() {
  const { id = "" } = useParams();
  const qc = useQueryClient();
  const q = useQuery({ queryKey: ["approval", id], queryFn: () => api.approval(id), retry: false });
  const identity = useConfirmIdentity("ap");
  const done = (a: Approval) => {
    qc.setQueryData<ApprovalDetails>(["approval", id], (old) => (old ? { ...old, ...a } : old));
    void qc.invalidateQueries({ queryKey: keys.notifications() });
  };
  const approve = useMutation({ mutationFn: () => api.approve(id, identity.values), onSuccess: (a) => (identity.clear(), done(a)) });
  const refuse = useMutation({ mutationFn: () => api.refuseApproval(id), onSuccess: done });
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (identity.ready && !approve.isPending) approve.mutate();
  };

  let body;
  if (q.isLoading) body = <Loader2Icon className="mx-auto size-6 animate-spin text-muted-foreground" />;
  else if (!q.data) body = <ErrorText id="ap-load">{q.error?.message}</ErrorText>;
  else if (q.data.stage !== "waiting") {
    const o = outcome(q.data);
    body = (
      <div role="status" className="grid justify-items-center gap-2 text-center">
        {o.ok ? <CheckCircle2Icon className="size-9 text-brand" /> : <XCircleIcon className="size-9 text-muted-foreground" />}
        <p className="font-medium">{o.title}</p>
        {o.detail && <p className="text-sm text-muted-foreground">{o.detail}</p>}
      </div>
    );
  } else {
    const a = q.data;
    body = (
      <form onSubmit={submit} className="grid gap-3">
        <div className="grid gap-1 rounded-lg border bg-muted/40 p-3 text-sm">
          <p>{t("The API token “{name}” asks to:", { name: a.token })}</p>
          <p className="font-medium">{approvalWhat(a.operation, a.summary)}</p>
          <p className="font-mono text-xs text-muted-foreground">
            {a.method} {a.path}
          </p>
          <p className="text-xs text-muted-foreground">{t("Asked {time}. It expires {end} if nobody answers.", { time: formatDateTime(a.created_at), end: formatDateTime(a.expires_at) })}</p>
        </div>
        <Items a={a} />
        <Subjects a={a} />
        <p className="text-xs text-muted-foreground">{t("This can't be undone. Approve only what you expected the program to do.")}</p>
        {identity.fields(t("For your security, approvals need your password, or a sign-in within the last 10 minutes."), approve.error, "ap-error")}
        <ErrorText id="ap-error">{approve.error?.message ?? refuse.error?.message}</ErrorText>
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" variant="outline" disabled={refuse.isPending || approve.isPending} onClick={() => refuse.mutate()}>
            {t("Refuse")}
          </Button>
          <Button type="submit" variant="destructive" disabled={!identity.ready || approve.isPending}>
            {approve.isPending && <Loader2Icon className="animate-spin" />}
            {t("Approve")}
          </Button>
        </div>
      </form>
    );
  }

  return (
    <Frame toolbar={null} crumbs={[{ label: t("Approval") }]} icon={ShieldCheckIcon} upTo={null}>
      <div className="flex flex-1 justify-center overflow-y-auto p-6">
        <div className="grid h-fit w-full max-w-lg gap-4 rounded-xl border p-5">
          <h1 className="text-lg font-semibold">{t("Approval")}</h1>
          {body}
        </div>
      </div>
    </Frame>
  );
}
