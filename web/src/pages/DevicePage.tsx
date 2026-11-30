import { useState, type FormEvent } from "react";
import { useSearchParams } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckCircle2Icon, Loader2Icon, TerminalIcon, XCircleIcon } from "lucide-react";
import { api } from "@/api";
import { keys } from "@/api/queryKeys";
import { Frame } from "@/components/Frame";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { ErrorText } from "@/components/dialogs";
import { useConfirmIdentity } from "@/components/ConfirmIdentity";
import { useTokenChoices } from "@/components/TokenChoices";
import { t } from "@/lib/i18n";
import { formatDateTime } from "@/lib/utils";

/** A code as the server shows it: letters, a dash in the middle */
function shown(code: string) {
  const letters = code.toUpperCase().replace(/[^A-Z0-9]/g, "");
  return letters.length > 4 ? `${letters.slice(0, 4)}-${letters.slice(4, 8)}` : letters;
}

/**
 * `/device`: a command line asks to be signed in (`tfile auth login`). The person checks that the code is the one it
 * shows, chooses what its API token may do, in which folder and for how long, and approves; or denies. The program then
 * receives the token itself: the page never shows it.
 */
export function DevicePage() {
  const [params, setParams] = useSearchParams();
  const code = params.get("code") ?? "";
  const [typed, setTyped] = useState(code);
  const [done, setDone] = useState<"approved" | "denied" | null>(null);
  const qc = useQueryClient();
  const waiting = useQuery({ queryKey: ["device", code], queryFn: () => api.deviceSignIn(code), enabled: !!code && !done, retry: false });
  const identity = useConfirmIdentity("dv");
  const choices = useTokenChoices("dv");
  const [name, setName] = useState<string | null>(null);
  const shownName = name ?? waiting.data?.name ?? "";

  const approve = useMutation({
    mutationFn: () => api.approveDeviceSignIn(code, { name: shownName.trim(), ...choices.values, ...identity.values }),
    onSuccess: () => {
      setDone("approved");
      identity.clear();
      void qc.invalidateQueries({ queryKey: keys.apiTokens() });
      void qc.invalidateQueries({ queryKey: keys.notifications() });
    },
  });
  const deny = useMutation({ mutationFn: () => api.denyDeviceSignIn(code), onSuccess: () => setDone("denied") });

  const look = (e: FormEvent) => {
    e.preventDefault();
    if (typed.trim()) setParams({ code: shown(typed) });
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (shownName.trim() && identity.ready && !approve.isPending) approve.mutate();
  };

  let body;
  if (done) {
    body = (
      <div role="status" className="grid justify-items-center gap-2 text-center">
        {done === "approved" ? <CheckCircle2Icon className="size-9 text-brand" /> : <XCircleIcon className="size-9 text-muted-foreground" />}
        <p className="font-medium">{done === "approved" ? t("The command line is signed in") : t("The sign-in was denied")}</p>
        <p className="text-sm text-muted-foreground">
          {done === "approved"
            ? t("You can close this page and go back to the command line. Remove the token under API tokens in the account menu to sign it out.")
            : t("The command line gets nothing. You can close this page.")}
        </p>
      </div>
    );
  } else if (!code || waiting.isError) {
    body = (
      <form onSubmit={look} className="grid gap-3">
        <p className="text-sm text-muted-foreground">{t("Enter the code the command line shows.")}</p>
        <div className="grid gap-1.5">
          <Label htmlFor="dv-code">{t("Code")}</Label>
          <Input id="dv-code" value={typed} onChange={(e) => setTyped(e.target.value)} placeholder="XXXX-XXXX" autoComplete="off" autoCapitalize="characters" className="font-mono" />
        </div>
        <ErrorText id="dv-code-error">{waiting.error?.message}</ErrorText>
        <Button type="submit" disabled={!typed.trim()} className="justify-self-end">
          {t("Continue")}
        </Button>
      </form>
    );
  } else if (!waiting.data) {
    body = <Loader2Icon className="mx-auto size-6 animate-spin text-muted-foreground" />;
  } else {
    const w = waiting.data;
    body = (
      <form onSubmit={submit} className="grid gap-3">
        <div className="grid gap-1 rounded-lg border bg-muted/40 p-3 text-sm">
          <p>{t("A command line asks to sign in to your account. Approve it only if you started it and it shows this code:")}</p>
          <p className="font-mono text-2xl font-semibold tracking-widest">{w.user_code}</p>
          <p className="text-xs text-muted-foreground">{t("From {ip}, {time}", { ip: w.ip || "—", time: formatDateTime(w.created_at) })}</p>
        </div>
        <div className="grid gap-1.5">
          <Label htmlFor="dv-name">{t("Name")}</Label>
          <Input id="dv-name" value={shownName} maxLength={60} onChange={(e) => setName(e.target.value)} autoComplete="off" />
        </div>
        {choices.accessField}
        {choices.folderField}
        {choices.expiryField}
        {identity.fields(t("For your security, API tokens can only be created within 10 minutes of signing in."), approve.error, "dv-error")}
        <ErrorText id="dv-error">{approve.error?.message ?? deny.error?.message}</ErrorText>
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" variant="outline" disabled={deny.isPending || approve.isPending} onClick={() => deny.mutate()}>
            {t("Deny")}
          </Button>
          <Button type="submit" disabled={!shownName.trim() || !identity.ready || approve.isPending}>
            {approve.isPending && <Loader2Icon className="animate-spin" />}
            {t("Approve")}
          </Button>
        </div>
        {choices.picker}
      </form>
    );
  }

  return (
    <Frame toolbar={null} crumbs={[{ label: t("Sign in a command line") }]} icon={TerminalIcon} upTo={null}>
      <div className="flex flex-1 justify-center overflow-y-auto p-6">
        <div className="grid h-fit w-full max-w-md gap-4 rounded-xl border p-5">
          <h1 className="text-lg font-semibold">{t("Sign in a command line")}</h1>
          {body}
        </div>
      </div>
    </Frame>
  );
}
