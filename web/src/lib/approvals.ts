import { t } from "@/lib/i18n";

/** What an approval asks for, in the interface's language: the operations of the approval level (the server's
 * operations/list.rs); another one is shown with the server's own summary */
export function approvalWhat(operation: string | undefined, summary: string | undefined): string {
  switch (operation) {
    case "trash.delete":
      return t("Delete items in the trash for good");
    case "trash.empty":
      return t("Empty the trash");
    case "shares.create":
      return t("Make a share link");
    case "shares.update":
      return t("Change a share link");
    case "access.create":
      return t("Give a person or group access to an item");
    case "access.delete":
      return t("Take away access");
    case "access.restriction.update":
      return t("Restrict a folder, or lift the restriction");
    case "buckets.update":
      return t("Turn an S3 bucket on or off");
    case "buckets.delete":
      return t("Remove an S3 bucket");
    case "buckets.keys.revoke":
      return t("Turn an access key of an S3 bucket on or off");
    case "buckets.keys.delete":
      return t("Remove an access key of an S3 bucket");
    case "ftp-folders.update":
      return t("Change an FTP receive folder");
    case "ftp-folders.delete":
      return t("Remove an FTP receive folder");
    case "backups.snapshots.browse":
      return t("See what a folder held in a backup");
    case "storage.objects.list":
      return t("See the objects kept on a storage location");
    case "users.create":
      return t("Create an account");
    case "users.update":
      return t("Change an account");
    case "users.delete":
      return t("Delete an account");
    case "users.sessions.delete-all":
      return t("Sign an account out on every device");
    case "users.sessions.delete":
      return t("Sign an account out on one device");
    case "users.personal-space.create":
      return t("Give an account My files");
    case "users.personal-space.delete":
      return t("Take away an account's My files");
    case "groups.create":
      return t("Create a group");
    case "groups.update":
      return t("Change a group or its members");
    case "groups.delete":
      return t("Delete a group");
    case "settings.directory.sync":
      return t("Bring the accounts up to date with the directory");
    case "spaces.update":
      return t("Change a space");
    case "spaces.delete":
      return t("Delete a space and everything in it");
    case "settings.update":
      return t("Change the site settings");
    case "settings.email.test":
      return t("Send a test email");
    case "logs.archive.create":
      return t("Archive old log entries now");
    case "holds.create":
      return t("Place a legal hold");
    case "alerts.update":
      return t("Change the alerts to administrators");
    case "alerts.test":
      return t("Send a test alert");
    case "webhooks.create":
      return t("Create a file webhook");
    case "webhooks.update":
      return t("Change a file webhook");
    case "webhooks.delete":
      return t("Delete a file webhook");
    case "webhooks.test":
      return t("Send a test message to a file webhook");
    case "storage.update":
      return t("Change a storage location");
    case "storage.delete":
      return t("Remove a storage location");
    case "storage.default.update":
      return t("Make a storage location the default");
    case "storage.unused.delete":
      return t("Delete the unused objects of a storage location");
    case "moves.create":
      return t("Move spaces to another storage location");
    case "moves.cancel":
      return t("Stop a move of spaces");
    case "backups.copies.create":
      return t("Copy every space of a storage location to another");
    case "backups.import":
      return t("Find the backups kept on a storage location");
    case "backups.policies.create":
      return t("Create a backup schedule");
    case "backups.policies.update":
      return t("Change a backup schedule");
    case "backups.jobs.cancel":
      return t("Stop a running backup");
    case "backups.sets.delete":
      return t("Delete a backup and its snapshots");
    case "backups.snapshots.restore":
      return t("Restore from a backup");
    case "replicas.create":
      return t("Create a replica policy");
    case "replicas.update":
      return t("Change a replica policy");
    case "replicas.delete":
      return t("Delete a replica policy");
    case "replicas.purge":
      return t("Delete the replica copies a storage location keeps");
    case "replicas.promote":
      return t("Promote a replica's target");
    case "replicas.jobs.cancel":
      return t("Stop a running replica copy");
    default:
      return summary ?? operation ?? "";
  }
}
