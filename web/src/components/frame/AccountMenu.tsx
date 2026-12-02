import { useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { confirm } from "@/lib/confirm";
import { hasDrafts } from "@/lib/drafts";
import { leaveAfterSignOut } from "@/lib/signOut";
import {
  BotIcon,
  AppWindowIcon,
  BellIcon,
  ChevronsUpDownIcon,
  FingerprintIcon,
  HistoryIcon,
  KeyRoundIcon,
  KeySquareIcon,
  LanguagesIcon,
  Link2Icon,
  LogOutIcon,
  MonitorSmartphoneIcon,
  MoonIcon,
  ShieldCheckIcon,
  SunIcon,
} from "lucide-react";
import { api, type Me } from "@/api";
import { keys } from "@/api/queryKeys";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ChangePasswordDialog } from "@/components/ChangePasswordDialog";
import { LoginLogDialog } from "@/components/logs/LoginLog";
import { LinkedAccountsDialog } from "@/components/LinkedAccountsDialog";
import { DevicesDialog } from "@/components/DevicesDialog";
import { AppPasswordsDialog } from "@/components/AppPasswordsDialog";
import { ApiTokensDialog } from "@/components/ApiTokensDialog";
import { SftpKeysDialog } from "@/components/SftpKeysDialog";
import { TwoFactorDialog } from "@/components/TwoFactor";
import { PasskeysDialog } from "@/components/PasskeysDialog";
import { NotificationSettingsDialog } from "@/components/NotificationSettingsDialog";
import { useMe } from "@/lib/session";
import { useTheme, type ThemeMode } from "@/lib/theme";
import { errorMessage } from "@/lib/utils";
import { LANGS, lang, setLang, t, type Lang } from "@/lib/i18n";
import { useInterfaceStyle, type StyleChoice } from "@/lib/style";

/**
 * The signed-in user's menu at the bottom of the locations list: account settings, appearance, interface style,
 * language and signing out. `usage`: how much of "My files" is used; null for someone without it.
 */
export function AccountMenu({ usage }: { usage: string | null }) {
  const me = useMe();
  const qc = useQueryClient();
  const style = useInterfaceStyle();
  const { dark, mode, canToggle, setMode } = useTheme();
  const [failedAvatar, setFailedAvatar] = useState<string | null>(null);
  const [changingPassword, setChangingPassword] = useState(false);
  const [showLogins, setShowLogins] = useState(false);
  const [showAccounts, setShowAccounts] = useState(false);
  const [showDevices, setShowDevices] = useState(false);
  const [showAppPasswords, setShowAppPasswords] = useState(false);
  const [showApiTokens, setShowApiTokens] = useState(false);
  const [showSftpKeys, setShowSftpKeys] = useState(false);
  const [showTwoFactor, setShowTwoFactor] = useState(false);
  const [showPasskeys, setShowPasskeys] = useState(false);
  const [showNotifications, setShowNotifications] = useState(false);

  const logout = async () => {
    if (hasDrafts() && !(await confirm({ title: t("Discard unsaved changes?"), confirmText: t("Sign out"), destructive: true }))) return;
    try {
      await api.logout();
    } catch (error) {
      toast.error(errorMessage(error, t("Sign out")));
      return;
    }
    leaveAfterSignOut(me.id);
  };

  /** Saved with the account first, so the language follows them to their other devices */
  const chooseLanguage = async (next: Lang) => {
    try {
      await api.setLanguage(next);
    } catch (e) {
      toast.error(errorMessage(e, t("Couldn't save the language")));
      return;
    }
    setLang(next);
  };

  /** Saved with the account, so the style follows them to their other devices */
  const chooseStyle = async (next: StyleChoice) => {
    try {
      await api.setStyle(next);
    } catch (e) {
      toast.error(errorMessage(e, t("Couldn't save the interface style")));
      return;
    }
    qc.setQueryData<Me>(keys.me(), (old) => old && { ...old, style: next });
  };

  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger render={<button type="button" className="flex items-center gap-2 rounded px-1 py-1 text-left hover:bg-muted" />}>
          <span
            aria-hidden
            className="relative flex size-6 shrink-0 items-center justify-center overflow-hidden rounded-full bg-brand text-[11px] font-medium text-brand-foreground uppercase"
          >
            {(me.display_name || me.username).slice(0, 1)}
            {me.avatar_url && failedAvatar !== me.avatar_url && (
              <img alt="" className="absolute inset-0 size-full object-cover" src={me.avatar_url} referrerPolicy="no-referrer" onError={() => setFailedAvatar(me.avatar_url ?? null)} />
            )}
          </span>
          <span className="min-w-0 flex-1 truncate text-xs" title={me.display_name ? me.username : undefined}>
            {me.display_name || me.username}
          </span>
          <ChevronsUpDownIcon className="size-3.5 text-muted-foreground" />
        </DropdownMenuTrigger>
        <DropdownMenuContent side="top" className="w-52">
          {!me.single_user && (
            <>
              <div className="px-1.5 py-1 text-xs text-muted-foreground">
                {usage === null
                  ? me.role === "admin"
                    ? t("Administrator")
                    : me.guest
                      ? t("Guest")
                      : t("Standard user")
                  : me.role === "admin"
                    ? t("Administrator · {size} used", { size: usage })
                    : t("User · {size} used", { size: usage })}
              </div>
              <DropdownMenuSeparator />
              <DropdownMenuItem onClick={() => setChangingPassword(true)}>
                <KeyRoundIcon /> {t("Change password")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowTwoFactor(true)}>
                <ShieldCheckIcon /> {t("Two-factor sign-in")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowPasskeys(true)}>
                <FingerprintIcon /> {t("Passkeys")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowAccounts(true)}>
                <Link2Icon /> {t("Sign-in methods")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowDevices(true)}>
                <MonitorSmartphoneIcon /> {t("Devices")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowAppPasswords(true)}>
                <KeySquareIcon /> {t("App passwords")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowApiTokens(true)}>
                <BotIcon /> {t("API tokens")}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={() => setShowLogins(true)}>
                <HistoryIcon /> {t("My sign-in history")}
              </DropdownMenuItem>
              {me.sftp_keys && (
                <DropdownMenuItem onClick={() => setShowSftpKeys(true)}>
                  <KeySquareIcon /> {t("SFTP keys")}
                </DropdownMenuItem>
              )}
              <DropdownMenuItem onClick={() => setShowNotifications(true)}>
                <BellIcon /> {t("Notification settings")}
              </DropdownMenuItem>
            </>
          )}
          {canToggle && (
            <DropdownMenuSub>
              <DropdownMenuSubTrigger>
                {dark ? <MoonIcon /> : <SunIcon />} {t("Appearance")}
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent>
                <DropdownMenuRadioGroup value={mode} onValueChange={(v) => setMode(v as ThemeMode)}>
                  <DropdownMenuRadioItem value="system">{t("Use system setting")}</DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="light">{t("Light")}</DropdownMenuRadioItem>
                  <DropdownMenuRadioItem value="dark">{t("Dark")}</DropdownMenuRadioItem>
                </DropdownMenuRadioGroup>
              </DropdownMenuSubContent>
            </DropdownMenuSub>
          )}
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>
              <AppWindowIcon /> {t("Interface style")}
            </DropdownMenuSubTrigger>
            <DropdownMenuSubContent className="w-64">
              <div className="px-1.5 py-1 text-xs text-muted-foreground">{t("How the file explorer is laid out, and which keys do what. Saved with your account.")}</div>
              <DropdownMenuRadioGroup value={me.style} onValueChange={(v) => void chooseStyle(v as StyleChoice)}>
                <DropdownMenuRadioItem value="auto">
                  {style.style === "mac" ? t("Automatic (Mac style on this device)") : t("Automatic (Windows style on this device)")}
                </DropdownMenuRadioItem>
                <DropdownMenuRadioItem value="windows">{t("Windows style")}</DropdownMenuRadioItem>
                <DropdownMenuRadioItem value="mac">{t("Mac style")}</DropdownMenuRadioItem>
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>
              <LanguagesIcon /> {t("Language")}
              {lang !== "en" && " · Language"}
            </DropdownMenuSubTrigger>
            <DropdownMenuSubContent>
              <DropdownMenuRadioGroup value={lang} onValueChange={(v) => void chooseLanguage(v as Lang)}>
                {LANGS.map((l) => (
                  <DropdownMenuRadioItem key={l.id} value={l.id}>
                    {l.label}
                  </DropdownMenuRadioItem>
                ))}
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
          {!me.single_user && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuItem onClick={logout}>
                <LogOutIcon /> {t("Sign out")}
              </DropdownMenuItem>
            </>
          )}
          {/* Which release runs: only people who are signed in are told */}
          <div className="px-1.5 pt-1 pb-0.5 text-[11px] text-muted-foreground/80 select-text">{t("ThirtyFile {version}", { version: me.version })}</div>
        </DropdownMenuContent>
      </DropdownMenu>
      {changingPassword && <ChangePasswordDialog onClose={() => setChangingPassword(false)} />}
      {showAccounts && <LinkedAccountsDialog onClose={() => setShowAccounts(false)} />}
      {showDevices && <DevicesDialog onClose={() => setShowDevices(false)} />}
      {showAppPasswords && <AppPasswordsDialog onClose={() => setShowAppPasswords(false)} />}
      {showApiTokens && <ApiTokensDialog onClose={() => setShowApiTokens(false)} />}
      {showSftpKeys && <SftpKeysDialog onClose={() => setShowSftpKeys(false)} />}
      {showTwoFactor && <TwoFactorDialog onClose={() => setShowTwoFactor(false)} />}
      {showPasskeys && <PasskeysDialog onClose={() => setShowPasskeys(false)} />}
      {showNotifications && <NotificationSettingsDialog onClose={() => setShowNotifications(false)} />}
      {showLogins && (
        <LoginLogDialog
          title={t("My sign-in history")}
          description={t('If you see an IP address or device you don\'t recognize, sign it out under "Devices". If you sign in with a password, change it too.')}
          onClose={() => setShowLogins(false)}
        />
      )}
    </>
  );
}
