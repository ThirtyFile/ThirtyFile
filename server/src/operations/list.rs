//! The operations (see the module). Add a route here to let tokens call it; otherwise list it in not_offered.rs.

use super::{Cli, Header, Kind, Level, Operation, Permission};
#[cfg(test)]
use crate::{
    access_review, admin, alerts, api_tokens, approvals, archive, backups, contentsearch, directory, downloads, drives, file_hooks, files, ftp, guests, history,
    holds, jobs, location_tools, locations, logs, mail, metrics, moves, nodes, paths, pdf, replicas, restrictions, s3, sessions, sftp, shares, signin, sso, tags,
    thumbnails, upload, usage, versions,
};

/// An operation's arguments on a command line: the positional ones, and which fields name items
const fn args(positional: &'static [&'static str], items: &'static [&'static str]) -> Cli {
    Cli { positional, items, ..Cli::NONE }
}

/// As `args`, for an operation that takes something away
const fn removes(positional: &'static [&'static str], items: &'static [&'static str]) -> Cli {
    Cli { destructive: true, ..args(positional, items) }
}

macro_rules! op {
    ($method:ident $path:literal => $($handler:ident)::+, $id:literal, $kind:ident, $permission:ident, $summary:literal $(, $field:ident: $value:expr)*) => {{
        // The usual values, then what this operation says otherwise
        #[allow(unused_mut, reason = "most operations say nothing else")]
        let mut operation = Operation {
            method: stringify!($method),
            path: $path,
            id: $id,
            kind: Kind::$kind,
            permission: Permission::$permission,
            level: Level::Direct,
            summary: $summary,
            preview: None,
            headers: &[],
            body_type: None,
            file: false,
            cli: Cli::NONE,
            #[cfg(test)]
            handler: super::describe::handler!($($handler)::+),
        };
        $(operation.$field = $value;)*
        operation
    }};
}

const BASE_VERSION: &[Header] = &[("x-base-version", false, "The file's updated_at the new content is based on: the save is refused when the file changed since")];
const TUS: Header = ("tus-resumable", false, "The tus protocol version, 1.0.0");
const UPLOAD_CREATE: &[Header] = &[
    TUS,
    ("upload-length", true, "Size of the file in bytes"),
    ("upload-metadata", true, "tus metadata, values in base64: filename, parentId, and optionally relativePath, batchId and onConflict (keep or replace)"),
];
const UPLOAD_HEAD: &[Header] = &[TUS];
const UPLOAD_PATCH: &[Header] = &[TUS, ("upload-offset", true, "Where in the file the body starts: the offset the server has")];

/// Every operation, grouped by what it works on
pub const OPERATIONS: &[Operation] = &[
    op!(GET "/spec" => super::spec, "spec.get", Support, Any, "Get this description of the operations"),
    op!(GET "/auth/me" => signin::me, "auth.me", Support, Any, "Get the account the request is signed in as"),
    op!(DELETE "/auth/token" => api_tokens::revoke_own, "auth.token.revoke", Support, Any, "Stop the API token the request signs in with"),
    op!(GET "/approvals/{id}" => approvals::get, "approvals.get", Command, Any, "Get where an approval stands, and the result once it ran", cli: args(&["id"], &[])),
    op!(GET "/jobs/{id}" => jobs::get, "jobs.get", Command, Any, "Get the progress and result of a long task", cli: args(&["id"], &[])),
    // ───── Spaces, files and folders ─────
    op!(GET "/drives" => drives::list, "spaces.list", Command, FilesRead, "List the spaces the account can open"),
    op!(GET "/nodes/{id}" => nodes::get, "files.get", Command, FilesRead, "Get information about a file or folder", cli: args(&["id"], &["id"])),
    op!(GET "/nodes/{id}/children" => nodes::children, "files.list", Command, FilesRead, "List what a folder holds", cli: args(&["id"], &["id"])),
    op!(GET "/nodes/{id}/shortcuts" => nodes::shortcuts, "files.shortcuts", Support, FilesRead, "List the shortcuts in a folder (mounts and links that open elsewhere) and what it holds that isn't shown (single-user mode)"),
    op!(POST "/nodes/find" => paths::find, "files.find", Support, FilesRead, "Find the item a path names"),
    op!(GET "/search" => nodes::search, "files.search", Command, FilesRead, "Search by name, type, size, date, owner, tags and content", cli: args(&["q"], &["in"])),
    op!(GET "/recent" => nodes::recent, "files.recent.list", Command, FilesRead, "List the files opened or changed lately"),
    op!(GET "/favorites" => nodes::favorites, "files.favorites.list", Command, FilesRead, "List the favorites"),
    op!(POST "/nodes/favorite" => nodes::set_favorite, "files.favorites.update", Command, FilesWrite, "Add or remove favorites", cli: args(&["ids"], &["ids"])),
    op!(GET "/shared-with-me" => nodes::shared_with_me, "files.shared.list", Command, FilesRead, "List what others shared with the account"),
    op!(POST "/nodes/contents" => nodes::contents, "files.usage", Command, FilesRead, "Count the files, folders and bytes below some items", cli: args(&["ids"], &["ids"])),
    op!(POST "/folders" => nodes::create_folder, "files.folders.create", Command, FilesWrite, "Create a folder", cli: Cli { items: &["parent_id"], new_item: Some(("parent_id", "name")), ..Cli::NONE }),
    op!(PATCH "/nodes/{id}" => nodes::rename, "files.rename", Command, FilesWrite, "Rename a file or folder", cli: args(&["id", "name"], &["id"])),
    op!(POST "/nodes/rename" => nodes::rename_many, "files.rename-many", Command, FilesWrite, "Rename several items at once, all or none"),
    op!(POST "/nodes/move" => nodes::move_nodes, "files.move", Command, FilesWrite, "Move items into a folder", preview: Some("files.conflicts"), cli: args(&["ids", "dest_id"], &["ids", "dest_id"])),
    op!(POST "/nodes/copy" => nodes::copy_nodes, "files.copy", Command, FilesWrite, "Copy items into a folder", preview: Some("files.conflicts"), cli: args(&["ids", "dest_id"], &["ids", "dest_id"])),
    op!(POST "/nodes/conflicts" => nodes::conflicts, "files.conflicts", Support, FilesRead, "Find the names already taken in a folder"),
    op!(GET "/files/{id}/content" => files::content, "files.download", Command, FilesRead, "Download a file", file: true, cli: args(&["id"], &["id"])),
    op!(PUT "/files/{id}/content" => files::save_content, "files.content.update", Command, FilesWrite, "Replace what a file holds", headers: BASE_VERSION, cli: args(&["id"], &["id"])),
    // ───── Uploads (tus 1.0) ─────
    op!(POST "/uploads" => upload::create, "files.upload", Command, FilesWrite, "Start a resumable upload", headers: UPLOAD_CREATE),
    op!(OPTIONS "/uploads" => upload::options, "files.uploads.options", Interface, FilesWrite, "Tell which tus extensions uploads support"),
    op!(HEAD "/uploads/{id}" => upload::head, "files.uploads.head", Support, FilesWrite, "Get how much of an upload has arrived", headers: UPLOAD_HEAD),
    op!(PATCH "/uploads/{id}" => upload::patch, "files.uploads.append", Support, FilesWrite, "Send the next part of an upload",
        headers: UPLOAD_PATCH, body_type: Some("application/offset+octet-stream")),
    op!(DELETE "/uploads/{id}" => upload::delete, "files.uploads.delete", Command, FilesWrite, "Give up an upload", headers: UPLOAD_HEAD, cli: removes(&["id"], &[])),
    // ───── Downloading several items ─────
    op!(GET "/download" => downloads::download, "files.downloads.get", Support, FilesRead, "Download several items as one ZIP file", file: true),
    op!(POST "/download" => downloads::create_download_link, "files.downloads.create", Support, FilesRead, "Make an address that downloads several items"),
    op!(GET "/download/{link}" => downloads::download_by_link, "files.downloads.follow", Support, FilesRead, "Download from such an address", file: true),
    // ───── Versions ─────
    op!(GET "/files/{id}/versions" => versions::list, "files.versions.list", Command, FilesRead, "List the earlier versions of a file", cli: args(&["id"], &["id"])),
    op!(GET "/files/{id}/text" => contentsearch::file_text, "files.text.get", Command, FilesRead, "Get the text read from a file for search inside files", cli: args(&["id"], &["id"])),
    op!(GET "/files/{id}/versions/{version}/content" => versions::content, "files.versions.download", Command, FilesRead, "Download an earlier version", file: true, cli: args(&["id", "version"], &["id"])),
    op!(POST "/files/{id}/versions/{version}/restore" => versions::restore, "files.versions.restore", Command, FilesWrite, "Make an earlier version the current one", cli: args(&["id", "version"], &["id"])),
    // ───── ZIP and PDF files ─────
    op!(POST "/archive/compress" => archive::compress, "files.archive.create", Command, FilesWrite, "Compress items into a ZIP file", cli: args(&["ids", "parent_id"], &["ids", "parent_id"])),
    op!(POST "/archive/extract" => archive::extract, "files.archive.extract", Command, FilesWrite, "Extract a ZIP file, or some of it", cli: args(&["id"], &["id"])),
    op!(GET "/archive/{id}/entries" => archive::entries, "files.archive.list", Command, FilesRead, "List what a ZIP file holds", cli: args(&["id"], &["id"])),
    op!(GET "/archive/{id}/entries/{index}" => archive::entry, "files.archive.download", Command, FilesRead, "Download one file out of a ZIP file", file: true, cli: args(&["id", "index"], &["id"])),
    op!(POST "/pdf/pages" => pdf::api::pages, "files.pdf.update", Command, FilesWrite, "Reorder, turn or remove the pages of a PDF file", cli: args(&["id"], &["id"])),
    op!(POST "/pdf/split" => pdf::api::split, "files.pdf.split", Command, FilesWrite, "Split a PDF file", cli: args(&["id"], &["id"])),
    op!(POST "/pdf/combine" => pdf::api::combine_files, "files.pdf.combine", Command, FilesWrite, "Combine PDF files and images into one PDF file", cli: args(&["ids"], &["ids"])),
    // ───── Trash ─────
    op!(POST "/nodes/trash" => nodes::trash, "files.trash", Command, FilesTrash, "Move items to the trash", cli: removes(&["ids"], &["ids"])),
    op!(GET "/trash" => nodes::list_trash, "trash.list", Command, FilesRead, "List the trash"),
    op!(POST "/trash/restore" => nodes::restore, "trash.restore", Command, FilesTrash, "Put items back from the trash",
        preview: Some("files.conflicts"), cli: args(&["ids"], &[])),
    op!(POST "/trash/delete" => nodes::delete_forever, "trash.delete", Command, FilesPurge, "Delete items in the trash for good", level: Level::Approval, cli: removes(&["ids"], &[])),
    op!(GET "/trash/empty" => nodes::empty_trash_preview, "trash.empty-preview", Support, FilesRead, "Tell what emptying the trash would delete"),
    op!(POST "/trash/empty" => nodes::empty_trash, "trash.empty", Command, FilesPurge, "Delete everything in the trash for good",
        level: Level::Approval, preview: Some("trash.empty-preview"), cli: removes(&[], &[])),
    // ───── Tags and smart folders ─────
    op!(GET "/tags" => tags::list, "tags.list", Command, FilesRead, "List your tags"),
    op!(POST "/tags" => tags::create, "tags.create", Command, FilesWrite, "Create a tag", cli: args(&["name"], &[])),
    op!(PATCH "/tags/{id}" => tags::update, "tags.update", Command, FilesWrite, "Rename or recolor a tag", cli: args(&["id"], &[])),
    op!(DELETE "/tags/{id}" => tags::delete, "tags.delete", Command, FilesWrite, "Delete a tag", cli: removes(&["id"], &[])),
    op!(GET "/tags/{id}/items" => nodes::tagged, "tags.items.list", Command, FilesRead, "List the items with a tag", cli: args(&["id"], &[])),
    op!(POST "/nodes/tags" => tags::apply, "files.tags.update", Command, FilesWrite, "Put tags on items or take them off", cli: args(&["ids"], &["ids"])),
    op!(GET "/smart-folders" => nodes::smart_folders, "smart-folders.list", Command, FilesRead, "List your smart folders"),
    op!(POST "/smart-folders" => nodes::create_smart_folder, "smart-folders.create", Command, FilesWrite, "Save a search as a smart folder", cli: args(&["name"], &[])),
    op!(GET "/smart-folders/{id}" => nodes::smart_folder, "smart-folders.get", Command, FilesRead, "Get a smart folder", cli: args(&["id"], &[])),
    op!(PATCH "/smart-folders/{id}" => nodes::update_smart_folder, "smart-folders.update", Command, FilesWrite, "Change a smart folder", cli: args(&["id"], &[])),
    op!(DELETE "/smart-folders/{id}" => nodes::delete_smart_folder, "smart-folders.delete", Command, FilesWrite, "Delete a smart folder", cli: removes(&["id"], &[])),
    op!(GET "/smart-folders/{id}/items" => nodes::smart_items, "smart-folders.items.list", Command, FilesRead, "List what a smart folder finds", cli: args(&["id"], &[])),
    // ───── Sharing and access (#756): seeing is direct; what makes something public or changes who has access waits for
    // an approval. Handing out a new credential (an S3 key, an FTP password) is for the browser only (not_offered.rs) ─────
    op!(GET "/shares" => shares::list, "shares.list", Command, SharesRead, "List share links"),
    op!(POST "/shares" => shares::create, "shares.create", Command, SharesManage, "Make a share link of an item",
        level: Level::Approval, cli: Cli { items: &["node_id"], positional: &["node_id"], ..Cli::NONE }),
    op!(PATCH "/shares/{id}" => shares::update, "shares.update", Command, SharesManage, "Change a share link", level: Level::Approval, cli: args(&["id"], &[])),
    op!(DELETE "/shares/{id}" => shares::delete, "shares.delete", Command, SharesManage, "Turn off a share link", cli: removes(&["id"], &[])),
    op!(GET "/share-access" => history::share_access, "shares.access-log.list", Command, SharesRead, "List who opened share links"),
    op!(GET "/nodes/{id}/access" => drives::access, "access.list", Command, SharesRead, "List who has access to an item", cli: args(&["id"], &["id"])),
    op!(POST "/nodes/{id}/access" => drives::grant, "access.create", Command, AccessManage, "Give a person or group access to an item",
        level: Level::Approval, cli: args(&["id"], &["id"])),
    op!(DELETE "/grants/{id}" => drives::revoke, "access.delete", Command, AccessManage, "Take away access", level: Level::Approval, cli: removes(&["id"], &[])),
    op!(GET "/nodes/{id}/restriction" => restrictions::preview, "access.restriction.get", Command, SharesRead,
        "Tell who would keep access if a folder were restricted", cli: args(&["id"], &["id"])),
    op!(POST "/nodes/{id}/restriction" => restrictions::change, "access.restriction.update", Command, AccessManage, "Restrict a folder, or lift it",
        level: Level::Approval, cli: args(&["id"], &["id"])),
    op!(GET "/directory" => drives::directory, "directory.list", Command, SharesRead, "Find the people and groups access can be given to"),
    op!(GET "/activity" => history::activity, "activity.list", Command, SharesRead, "List the activity log of spaces you manage"),
    op!(GET "/activity/export" => history::export_activity, "activity.export", Command, SharesRead, "Export the activity log"),
    op!(GET "/s3/options" => s3::config::options, "buckets.options.get", Command, SharesRead, "Tell how S3 buckets are reached"),
    op!(GET "/s3/buckets" => s3::manage::list, "buckets.list", Command, SharesRead, "List published S3 buckets"),
    op!(PATCH "/s3/buckets/{id}" => s3::manage::update, "buckets.update", Command, SharesManage, "Turn an S3 bucket on or off",
        level: Level::Approval, cli: args(&["id"], &[])),
    op!(DELETE "/s3/buckets/{id}" => s3::manage::delete, "buckets.delete", Command, SharesManage, "Remove an S3 bucket", level: Level::Approval, cli: removes(&["id"], &[])),
    op!(PATCH "/s3/buckets/{id}/keys/{key}" => s3::manage::revoke_key, "buckets.keys.revoke", Command, SharesManage, "Turn an access key of an S3 bucket on or off",
        level: Level::Approval, cli: args(&["id", "key"], &[])),
    op!(DELETE "/s3/buckets/{id}/keys/{key}" => s3::manage::delete_key, "buckets.keys.delete", Command, SharesManage, "Remove an access key of an S3 bucket",
        level: Level::Approval, cli: removes(&["id", "key"], &[])),
    op!(GET "/ftp/options" => ftp::config::options, "ftp-folders.options.get", Command, SharesRead, "Tell how FTP receive folders are reached"),
    op!(GET "/ftp/folders" => ftp::manage::list, "ftp-folders.list", Command, SharesRead, "List FTP receive folders"),
    op!(PATCH "/ftp/folders/{id}" => ftp::manage::update, "ftp-folders.update", Command, SharesManage, "Change an FTP receive folder",
        level: Level::Approval, cli: args(&["id"], &[])),
    op!(DELETE "/ftp/folders/{id}" => ftp::manage::delete, "ftp-folders.delete", Command, SharesManage, "Remove an FTP receive folder",
        level: Level::Approval, cli: removes(&["id"], &[])),
    // ───── Reading the Control panel (#757): for an administrator's token with admin.read. The handlers still require an
    // administrator, and leave secrets out (api_tokens/admin_tests.rs). What shows names inside backups, or raw stored objects,
    // waits for an approval ─────
    op!(GET "/admin/settings" => admin::get_settings, "settings.get", Command, AdminRead, "Get the site settings"),
    op!(GET "/admin/email" => mail::get_settings, "settings.email.get", Command, AdminRead, "Get the email settings, without the password"),
    op!(GET "/admin/sso" => sso::get_settings, "settings.sso.get", Command, AdminRead, "Get the single sign-on settings, without client secrets"),
    op!(GET "/admin/directory" => directory::get, "settings.directory.get", Command, AdminRead, "Get the directory (LDAP) settings, without the password"),
    op!(GET "/admin/monitoring" => metrics::get_settings, "settings.monitoring.get", Command, AdminRead, "Get the monitoring settings, without the token"),
    op!(GET "/admin/sftp" => sftp::settings::get, "settings.sftp.get", Command, AdminRead, "Get the settings of the SFTP service"),
    op!(GET "/admin/s3" => s3::config::get, "settings.s3.get", Command, AdminRead, "Get the settings of the S3 service"),
    op!(GET "/admin/ftp" => ftp::config::get, "settings.ftp.get", Command, AdminRead, "Get the settings of the FTP service"),
    op!(GET "/admin/dashboard" => metrics::get_dashboard, "dashboard.get", Command, AdminRead, "Get the server's status at a glance"),
    op!(GET "/admin/usage" => usage::api::overview, "usage.get", Command, AdminRead, "Get how much storage is used, and by whom"),
    op!(GET "/admin/usage/history" => usage::api::history, "usage.history.list", Command, AdminRead, "List storage use over time"),
    op!(GET "/admin/users" => admin::list, "users.list", Command, AdminRead, "List the accounts"),
    op!(GET "/admin/users/{id}/guest-conversion" => guests::preview, "users.update-preview", Support, AdminRead,
        "Tell what turning a guest into a member would change"),
    op!(GET "/admin/users/{id}/sessions" => sessions::admin_list, "users.sessions.list", Command, AdminRead, "List the devices an account is signed in on",
        cli: args(&["id"], &[])),
    op!(GET "/admin/groups" => drives::list_groups, "groups.list", Command, AdminRead, "List the groups"),
    op!(GET "/admin/drives" => drives::admin_list, "spaces.all.list", Command, AdminRead, "List every space on the server"),
    op!(GET "/admin/access-review" => access_review::get, "access-review.get", Command, AdminRead, "Get the access review: who can open what, and what is shared"),
    op!(GET "/admin/holds" => holds::list, "holds.list", Command, AdminRead, "List legal holds"),
    op!(GET "/admin/holds/{id}/items" => holds::items, "holds.items.list", Command, AdminRead, "List what a legal hold keeps", cli: args(&["id"], &[])),
    op!(GET "/admin/content-search" => contentsearch::get, "content-search.get", Command, AdminRead, "Get the settings and state of content search"),
    op!(GET "/admin/alerts" => alerts::get, "alerts.get", Command, AdminRead, "Get the alert settings"),
    op!(GET "/admin/file-webhooks" => file_hooks::list, "webhooks.list", Command, AdminRead, "List file webhooks"),
    op!(GET "/login-log" => logs::login_log, "logs.sign-ins.list", Command, AdminRead, "List sign-ins"),
    op!(GET "/login-log/export" => logs::export_login_log, "logs.sign-ins.export", Command, AdminRead, "Export sign-ins"),
    op!(GET "/admin/errors" => logs::error_log, "logs.errors.list", Command, AdminRead, "List the errors the server recorded"),
    op!(GET "/admin/errors/export" => logs::export_errors, "logs.errors.export", Command, AdminRead, "Export the errors the server recorded"),
    op!(GET "/admin/logs" => logs::get_status, "logs.settings.get", Command, AdminRead, "Get how long logs are kept, and their archives"),
    op!(GET "/admin/logs/archives/{id}" => logs::download_archive, "logs.archive.download", Command, AdminRead, "Download an archive of old log entries",
        file: true, cli: args(&["id"], &[])),
    op!(GET "/admin/storage" => locations::list, "storage.list", Command, AdminRead, "List storage locations, without their credentials"),
    op!(GET "/admin/storage/{id}/spaces" => locations::spaces, "storage.spaces.list", Command, AdminRead, "List the spaces kept on a storage location",
        cli: args(&["id"], &[])),
    op!(GET "/admin/storage/{id}/browse" => location_tools::browse, "storage.objects.list", Command, AdminRead, "List the objects kept on a storage location",
        level: Level::Approval, cli: args(&["id"], &[])),
    op!(GET "/admin/storage/{id}/unused" => location_tools::unused_status, "storage.unused.get", Command, AdminRead,
        "Get the search for unused objects on a storage location", cli: args(&["id"], &[])),
    op!(GET "/admin/moves" => moves::list, "moves.list", Command, AdminRead, "List moves of spaces between storage locations"),
    op!(GET "/admin/backups" => backups::api::list, "backups.list", Command, AdminRead, "List backups, their policies and what is running"),
    op!(POST "/admin/backups/copies/preview" => backups::api::copy_preview, "backups.copies.create-preview", Support, AdminRead,
        "Tell what copying a storage location to another would copy"),
    op!(POST "/admin/backups/policies/next-runs" => backups::api::next_runs, "backups.policies.next-runs", Command, AdminRead,
        "Tell when a backup schedule would run next"),
    op!(GET "/admin/backups/snapshots/{id}/browse" => backups::api::browse, "backups.snapshots.browse", Command, AdminRead,
        "List what a folder held in a backup snapshot", level: Level::Approval, cli: args(&["id"], &[])),
    op!(POST "/admin/backups/snapshots/{id}/restore/preview" => backups::api::restore_preview, "backups.snapshots.restore-preview", Support, AdminRead,
        "Tell what restoring from a snapshot would do"),
    op!(GET "/admin/backups/database" => backups::database::get, "backups.database.get", Command, AdminRead, "Get the settings of database backups"),
    op!(GET "/admin/backups/database/copies" => backups::database::copies, "backups.database.list", Command, AdminRead, "List the copies of the database"),
    op!(GET "/admin/replicas" => replicas::api::list, "replicas.list", Command, AdminRead, "List replica policies and what is running"),
    op!(GET "/admin/replicas/{id}/promote" => replicas::api::promote_preview, "replicas.promote-preview", Support, AdminRead,
        "Tell what promoting a replica would do"),
    // ───── The web interface's own ─────
    op!(GET "/nodes/{id}/position" => nodes::position, "files.position", Interface, FilesRead, "Where an item is in a folder's list"),
    op!(POST "/nodes/{id}/select" => nodes::select, "files.select", Interface, FilesRead, "The ids of a range of a folder's list"),
    op!(GET "/smart-folders/{id}/position" => nodes::smart_position, "smart-folders.position", Interface, FilesRead, "Where an item is in a smart folder"),
    op!(POST "/smart-folders/{id}/select" => nodes::smart_select, "smart-folders.select", Interface, FilesRead, "The ids of a range of a smart folder"),
    op!(GET "/files/{id}/content/{name}" => files::content_named, "files.content.named", Interface, FilesRead, "A file under an address ending in its name", file: true),
    op!(GET "/files/{id}/thumbnail" => thumbnails::thumbnail, "files.thumbnail.get", Interface, FilesRead, "The thumbnail of a file", file: true),
    op!(PUT "/files/{id}/thumbnail" => thumbnails::upload_thumbnail, "files.thumbnail.update", Interface, FilesWrite, "Keep a thumbnail the browser made"),
];
