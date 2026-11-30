import { useState, type FormEvent } from "react";
import { useSearchParams } from "react-router";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { BotIcon, Loader2Icon } from "lucide-react";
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

/** The parameters of the client's request that go to the server as they came */
const ASKED = ["client_id", "redirect_uri", "response_type", "code_challenge", "code_challenge_method", "state"];

/**
 * `/oauth/authorize`: an MCP client (an AI agent) asks to connect (mcp/oauth.rs on the server). The person checks its
 * name and where the sign-in returns to, chooses what its API token may do, in which folder and for how long, and
 * approves with their password; the browser then goes back to the client with a one-time code. Or they deny.
 */
export function OauthPage() {
  const [params] = useSearchParams();
  const asked = Object.fromEntries(ASKED.flatMap((k) => (params.get(k) !== null ? [[k, params.get(k)!]] : [])));
  const query = new URLSearchParams(asked).toString();
  const q = useQuery({ queryKey: ["oauth", query], queryFn: () => api.oauthClient(query), retry: false });
  const qc = useQueryClient();
  const identity = useConfirmIdentity("oa");
  const choices = useTokenChoices("oa");
  const [name, setName] = useState<string | null>(null);
  const shownName = name ?? q.data?.client_name ?? "";
  const approve = useMutation({
    mutationFn: () => api.approveOauth({ ...asked, token: { name: shownName.trim(), ...choices.values, ...identity.values } }),
    onSuccess: (r) => {
      void qc.invalidateQueries({ queryKey: keys.apiTokens() });
      window.location.assign(r.redirect);
    },
  });
  const deny = () => {
    // Back to the client with a refusal: only to an address the server confirmed it registered
    const url = new URL(asked.redirect_uri);
    url.searchParams.set("error", "access_denied");
    if (asked.state) url.searchParams.set("state", asked.state);
    window.location.assign(url.toString());
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (shownName.trim() && identity.ready && !approve.isPending) approve.mutate();
  };

  let body;
  if (q.isLoading) body = <Loader2Icon className="mx-auto size-6 animate-spin text-muted-foreground" />;
  else if (!q.data) body = <ErrorText id="oa-load">{q.error?.message}</ErrorText>;
  else
    body = (
      <form onSubmit={submit} className="grid gap-3">
        <div className="grid gap-1 rounded-lg border bg-muted/40 p-3 text-sm">
          {/* Names are data: shown as text */}
          <p>{t("“{name}” asks to connect to your account.", { name: q.data.client_name })}</p>
          <p className="text-xs text-muted-foreground">
            {t("After you approve, it continues at {host}. Approve only an agent you are setting up yourself.", { host: q.data.redirect_host })}
          </p>
        </div>
        <div className="grid gap-1.5">
          <Label htmlFor="oa-name">{t("Name")}</Label>
          <Input id="oa-name" value={shownName} maxLength={60} onChange={(e) => setName(e.target.value)} autoComplete="off" />
        </div>
        {choices.accessField}
        {choices.folderField}
        {choices.expiryField}
        {identity.fields(t("For your security, API tokens can only be created within 10 minutes of signing in."), approve.error, "oa-error")}
        <ErrorText id="oa-error">{approve.error?.message}</ErrorText>
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" variant="outline" disabled={approve.isPending} onClick={deny}>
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

  return (
    <Frame toolbar={null} crumbs={[{ label: t("Connect an AI agent") }]} icon={BotIcon} upTo={null}>
      <div className="flex flex-1 justify-center overflow-y-auto p-6">
        <div className="grid h-fit w-full max-w-md gap-4 rounded-xl border p-5">
          <h1 className="text-lg font-semibold">{t("Connect an AI agent")}</h1>
          {body}
        </div>
      </div>
    </Frame>
  );
}
