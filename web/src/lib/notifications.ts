import { driveName, type AppNotification, type NotificationKind, type SmtpSecurity } from "@/api";
import { tServer } from "@/lib/i18n";
import { ROLE_LABEL } from "@/lib/drives";
import { t } from "@/lib/i18n";
import { formatBytes, formatDateTime } from "@/lib/utils";
import { approvalWhat } from "@/lib/approvals";

/** The kinds of notification, in the order the settings list them */
export const NOTIFICATION_KINDS: { kind: NotificationKind; label: string; desc: string }[] = [
  { kind: "shared", label: t("Shared with you"), desc: t("Someone shares a folder or file with you, or adds you to a space") },
  { kind: "space_full", label: t("Space almost full"), desc: t("A space you own or manage is 90% full") },
  { kind: "access_expiring", label: t("Access ending"), desc: t("Your access to something shared with you ends within 3 days") },
  { kind: "link_upload", label: t("Files received through a link"), desc: t("Someone uploads files through a link you made that accepts files") },
  { kind: "app_password", label: t("New app password or API token"), desc: t("An app password or API token is created for your account") },
  { kind: "approval", label: t("Approvals"), desc: t("One of your API tokens asks for something that waits for your approval") },
  { kind: "sign_in_method", label: t("New sign-in method"), desc: t("A Microsoft, Google, GitHub or other account is linked to yours") },
  { kind: "backup", label: t("Backups"), desc: t("Administrators: a backup fails, can't reach its location or is overdue, and when it works again") },
  { kind: "access_review", label: t("Access review"), desc: t("Administrators: a review of who can reach what is due") },
  { kind: "replica", label: t("Replicas"), desc: t("Administrators: replicas aren't kept as wanted (a location not working, damaged copies, or behind too long), and when they are again") },
];

/** Kinds only administrators get */
export const ADMIN_NOTIFICATION_KINDS: NotificationKind[] = ["backup", "replica", "access_review"];

/** The name as the app shows it elsewhere: spaces the system named itself are translated */
function shownName(n: AppNotification) {
  if (n.kind === "backup" && n.data.database) return t("Database");
  const name = n.data.name ?? "";
  const space = n.kind === "space_full" || n.data.item === "space";
  return space && n.data.drive_kind ? driveName({ kind: n.data.drive_kind, name }) : name;
}

/** The heading and the line below it for a notification */
export function notificationText(n: AppNotification): { title: string; detail: string } {
  const name = shownName(n);
  const d = n.data;
  const role = d.role ? ROLE_LABEL[d.role] : "";
  const ends = d.expires_at ? formatDateTime(d.expires_at) : "";
  switch (n.kind) {
    case "shared": {
      const by = d.by || t("Someone");
      const title = d.item === "space" ? t("{by} added you to the space “{name}”", { by, name }) : t("{by} shared “{name}” with you", { by, name });
      const detail = ends ? t("Role: {role} · Until {time}", { role, time: ends }) : t("Role: {role}", { role });
      return { title, detail };
    }
    case "space_full":
      return {
        title: t("The space “{name}” is almost full", { name }),
        detail: t("{used} of {quota} used ({percent}%)", { used: formatBytes(d.used ?? 0), quota: formatBytes(d.quota ?? 0), percent: d.percent ?? 0 }),
      };
    case "access_expiring":
      return { title: t("Your access to “{name}” ends soon", { name }), detail: t("{role} until {time}", { role, time: ends }) };
    case "link_upload": {
      const count = d.count ?? 1;
      return count > 1
        ? { title: t("{n} files arrived in “{name}” through a link", { n: count, name }), detail: t("The last one: {file}", { file: d.file ?? "" }) }
        : { title: t("“{file}” arrived in “{name}” through a link", { file: d.file ?? "", name }), detail: "" };
    }
    case "app_password":
      if (d.api_token)
        return {
          title: t("An API token “{name}” was created for your account", { name }),
          detail: t("From {ip}. If you didn't create it, remove it under API tokens and change your password.", { ip: d.ip || "—" }),
        };
      return {
        title: t("An app password “{name}” was created for your account", { name }),
        detail: t("From {ip}. If you didn't create it, remove it under App passwords and change your password.", { ip: d.ip || "—" }),
      };
    case "approval":
      return {
        title: t("The API token “{name}” asks for your approval", { name }),
        detail: t("{what}. Open it within ten minutes to see what it would change.", { what: approvalWhat(d.operation, d.summary) }),
      };
    case "sign_in_method":
      return {
        title: t("A {provider} account was linked to your account", { provider: d.label ?? "" }),
        detail: d.account
          ? t("{account}, from {ip}. If you didn't link it, unlink it under Sign-in methods and change your password.", { account: d.account, ip: d.ip || "—" })
          : t("From {ip}. If you didn't link it, unlink it under Sign-in methods and change your password.", { ip: d.ip || "—" }),
      };
    case "backup": {
      const since = d.since ? t("Newest complete snapshot: {time}", { time: formatDateTime(d.since) }) : t("No complete snapshot yet");
      switch (d.state) {
        case "failing":
          return { title: t("The backup “{name}” failed", { name }), detail: d.error ? tServer(d.error) : since };
        case "waiting":
          return { title: t("The backup “{name}” can't reach its location", { name }), detail: d.error ? tServer(d.error) : since };
        case "overdue":
          return { title: t("The backup “{name}” is overdue", { name }), detail: since };
        default:
          return { title: t("The backup “{name}” works again", { name }), detail: since };
      }
    }
    case "access_review":
      return { title: t("Access is due for review"), detail: t("A review is asked for every {n} days", { n: d.every_days ?? 0 }) };
    case "replica": {
      const copies = t("{current} of {wanted} copies current", { current: d.current ?? 0, wanted: d.wanted ?? 0 });
      return d.state === "degraded"
        ? { title: t("The replicas “{name}” need attention", { name }), detail: d.error ? tServer(d.error) : copies }
        : { title: t("The replicas “{name}” are kept again", { name }), detail: copies };
    }
    default:
      return { title: name, detail: "" };
  }
}

/** Where opening a notification goes: the folder or space, or the file's viewer */
export function notificationLink(n: AppNotification): string | null {
  if (n.kind === "backup") return "/admin/backups";
  if (n.kind === "replica") return "/admin/replicas";
  if (n.kind === "access_review") return "/admin/access";
  if (n.kind === "approval" && n.data.id) return `/approvals/${encodeURIComponent(n.data.id)}`;
  if (!n.node_id) return null;
  return n.data.item === "file" ? `/view/${encodeURIComponent(n.node_id)}` : `/files/${encodeURIComponent(n.node_id)}`;
}

/** The number on the bell: 99+ beyond 99 */
export function unreadBadge(unread: number): string {
  return unread > 99 ? "99+" : String(unread);
}

/** The usual port for each kind of email encryption */
export const SMTP_PORT: Record<SmtpSecurity, number> = { starttls: 587, tls: 465, none: 25 };

/** The port after choosing another encryption: its usual port, unless a port of its own had been entered */
export function portForSecurity(port: number, security: SmtpSecurity): number {
  return !port || Object.values(SMTP_PORT).includes(port) ? SMTP_PORT[security] : port;
}
