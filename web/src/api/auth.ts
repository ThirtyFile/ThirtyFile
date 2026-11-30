import { request, get, post, enc, qs, send } from "@/api/client";
import type {
  AuthOptions,
  SsoProvider,
  LinkedIdentity,
  Me,
  TwoFactorPending,
  TwoFactorSetup,
  TwoFactorStatus,
  Device,
  AppPassword,
  NewAppPassword,
  ApiToken,
  ApiPermission,
  NewApiToken,
  DeviceSignIn,
  Approval,
  ApprovalDetails,
} from "@/api/types";
import type { Lang } from "@/lib/i18n";
import type { StyleChoice } from "@/lib/style/device";

/** Signing in, two-factor sign-in, devices, app passwords and linked sign-in methods */
export const authApi = {
  me: () => get<Me>("/auth/me"),
  login: (username: string, password: string) => post<Me | TwoFactorPending>("/auth/login", { username, password }),
  /** The second step of signing in; after setting it up, the answer carries the recovery codes */
  loginCode: (ticket: string, code: string) => post<Me & { recovery_codes?: string[] }>("/auth/login/2fa", { ticket, code }),
  loginSetup: (ticket: string) => post<TwoFactorSetup>("/auth/login/2fa/setup", { ticket }),
  twoFactor: () => get<TwoFactorStatus>("/auth/2fa"),
  /** Once two-factor sign-in is on, changing it also takes a code from the app or a recovery code */
  startTwoFactor: (password: string, code?: string) => post<TwoFactorSetup>("/auth/2fa/setup", { password, code }),
  enableTwoFactor: (code: string) => post<{ recovery_codes: string[] }>("/auth/2fa/enable", { code }),
  disableTwoFactor: (password: string, code?: string) => post("/auth/2fa/disable", { password, code }),
  newRecoveryCodes: (password: string, code?: string) => post<{ recovery_codes: string[] }>("/auth/2fa/recovery-codes", { password, code }),
  /** With the administrator's own password (and code) */
  resetTwoFactor: (userId: number, password?: string, code?: string) => request("DELETE", `/admin/users/${userId}/2fa`, { password, code }),
  logout: () => post("/auth/logout"),
  changePassword: (current: string, next: string) => request("PUT", "/auth/password", { current, new: next }),
  /** Saves the language the person chose with their account (`""` forgets it), so it follows them to other devices */
  setLanguage: (lang: Lang | "") => request("PUT", "/auth/language", { lang }),
  /** Saves the interface style the person chose with their account */
  setStyle: (style: StyleChoice) => request("PUT", "/auth/style", { style }),
  /**
   * The same where it isn't known whether someone is signed in (the sign-in page, share links): saved when they are;
   * nothing happens, and nobody is sent to sign in, when they aren't
   */
  setLanguageIfSignedIn: (lang: Lang) =>
    send("/api/auth/language", { method: "PUT", credentials: "same-origin", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ lang }) }).then(
      () => undefined,
      () => undefined,
    ),
  authOptions: () => get<AuthOptions>("/auth/options"),
  forgotPassword: (account: string) => post("/auth/forgot", { account }),
  resetPassword: (token: string, next: string) => post("/auth/reset", { token, new: next }),
  devices: () => get<Device[]>("/auth/sessions"),
  signOutDevice: (id: string) => request("DELETE", `/auth/sessions/${encodeURIComponent(id)}`),
  signOutOtherDevices: () => post<{ removed: number }>("/auth/sessions/others"),
  userDevices: (userId: number) => get<Device[]>(`/admin/users/${userId}/sessions`),
  signOutUserDevice: (userId: number, id: string) => request("DELETE", `/admin/users/${userId}/sessions/${encodeURIComponent(id)}`),
  signOutUserDevices: (userId: number) => request<{ removed: number }>("DELETE", `/admin/users/${userId}/sessions`),
  appPasswords: () => get<AppPassword[]>("/auth/app-passwords"),
  createAppPassword: (req: { name: string; scope: "read" | "write"; expires_days?: number; password?: string; code?: string }) => post<NewAppPassword>("/auth/app-passwords", req),
  deleteAppPassword: (id: string) => request("DELETE", `/auth/app-passwords/${encodeURIComponent(id)}`),
  apiTokens: () => get<ApiToken[]>("/auth/api-tokens"),
  createApiToken: (req: { name: string; permissions: ApiPermission[]; expires_days: number; folder_id?: string; password?: string; code?: string }) =>
    post<NewApiToken>("/auth/api-tokens", req),
  deleteApiToken: (id: string) => request("DELETE", `/auth/api-tokens/${encodeURIComponent(id)}`),
  /** A command line waiting to be signed in through the browser (`tfile auth login`) */
  deviceSignIn: (code: string) => get<DeviceSignIn>(`/auth/device/${encodeURIComponent(code)}`),
  approveDeviceSignIn: (code: string, req: { name: string; permissions: ApiPermission[]; expires_days: number; folder_id?: string; password?: string; code?: string }) =>
    post<{ ok: true; api_token: ApiToken }>(`/auth/device/${encodeURIComponent(code)}/approve`, req),
  denyDeviceSignIn: (code: string) => post<{ ok: true }>(`/auth/device/${encodeURIComponent(code)}/deny`, {}),
  /** An MCP client signing in with OAuth (mcp/oauth.rs): what the page shows, and approving it */
  oauthClient: (query: string) => get<{ client_name: string; redirect_host: string }>(`/oauth/authorize?${query}`),
  approveOauth: (req: Record<string, unknown>) => post<{ redirect: string }>("/oauth/authorize", req),
  /** What an API token asks for that waits for the person's approval (approvals.rs) */
  approval: (id: string) => get<ApprovalDetails>(`/approvals/${encodeURIComponent(id)}/details`),
  approve: (id: string, req: { password?: string; code?: string }) => post<Approval>(`/approvals/${encodeURIComponent(id)}/approve`, req),
  refuseApproval: (id: string) => post<Approval>(`/approvals/${encodeURIComponent(id)}/refuse`, {}),
  ssoProviders: () => get<SsoProvider[]>("/auth/sso/providers"),
  /** Start a third-party login (full-page redirect); link = link to the currently signed-in account */
  ssoStartUrl: (provider: string, next: string) => enc`/api/auth/sso/${provider}/start` + qs({ next }),
  /** Linking starts with a request from this page, which returns where to go next */
  /** Linking takes the current password (and a two-factor code); accounts without a password, a recent sign-in */
  ssoLink: (provider: string, next: string, password?: string, code?: string) => post<{ url: string }>(enc`/auth/sso/${provider}/link`, { next, password, code }),
  myIdentities: () => get<{ linked: LinkedIdentity[]; available: string[] }>("/auth/identities"),
  unlinkIdentity: (provider: string) => request("DELETE", enc`/auth/identities/${provider}`),
};
