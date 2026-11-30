//! The command-line syntax: the commands made from the server's description, the ones written by hand, and the flags
//! every command shares.

use std::collections::BTreeMap;

use clap::{Arg, ArgAction, Command, builder::PossibleValuesParser};

use crate::{
    VERSION,
    spec::{Kind, Operation, Spec},
};

/// The flags every command takes
const SHARED: [&str; 16] =
    ["profile", "space", "json", "body", "dry-run", "force", "limit", "cursor", "all", "wait", "no-wait", "timeout", "if-version", "on-conflict", "output", "quiet"];

/// Fields that a shared flag sets (the page's cursor, what to do about taken names), or that a command line has no
/// use for
const NOT_FLAGS: [&str; 5] = ["limit", "after", "resolutions", "download", "tz"];

/// The flag of a field: `min_size` is `--min-size`
pub fn flag(field: &str) -> String {
    let name = field.replace('_', "-");
    if SHARED.contains(&name.as_str()) || matches!(name.as_str(), "help" | "version") { format!("field-{name}") } else { name }
}

/// The id of a field's flag among clap's matches
pub fn key(field: &str) -> String {
    format!("field:{field}")
}

/// The arguments of an operation in order, as `(name, takes any number)`: its positional fields, the new item's path,
/// and the file holding a body that isn't JSON
pub fn arguments(op: &Operation) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    for name in &op.positional {
        let many = matches!(op.field(name).map(|f| &f.kind), Some(Kind::List(_)));
        out.push((name.clone(), many));
    }
    if op.new_item.is_some() {
        out.push(("path".into(), false));
    }
    if op.raw_body.is_some() {
        out.push(("file".into(), false));
    }
    out
}

/// How an argument is written in the usage line
fn written(op: &Operation, name: &str, many: bool) -> String {
    let item = op.items.iter().any(|i| i == name);
    let word = match name {
        "ids" if item => "ITEM".to_string(),
        "id" if item => "ITEM".to_string(),
        "ids" => "ID".to_string(),
        "dest_id" | "parent_id" => "FOLDER".to_string(),
        "file" => "FILE|-".to_string(),
        "path" => "PATH".to_string(),
        "q" => "WORDS".to_string(),
        other => other.to_uppercase(),
    };
    // A listing of a folder without one lists the space itself
    if op.command == ["files", "list"] {
        return format!("[{word}]");
    }
    if many { format!("<{word}>...") } else { format!("<{word}>") }
}

fn generated(op: &Operation) -> Command {
    let name = op.command.last().expect("a command has words").clone();
    let usage: Vec<String> = arguments(op).iter().map(|(name, many)| written(op, name, *many)).collect();
    let mut about = op.summary.clone();
    if op.level == "approval" {
        about.push_str(" (an API token waits for your approval in the browser)");
    }
    let mut command = Command::new(name).about(about).override_usage(format!("{} {} [OPTIONS]", op.typed(), usage.join(" ")));
    if !usage.is_empty() {
        command = command.arg(Arg::new("arguments").value_name("ARGUMENTS").num_args(0..).help(usage.join(" ")));
    }
    let taken: Vec<&String> = op.positional.iter().chain(op.new_item.iter().flat_map(|(a, b)| [a, b])).collect();
    for field in &op.fields {
        if taken.contains(&&field.name) || NOT_FLAGS.contains(&field.name.as_str()) {
            continue;
        }
        let mut arg = Arg::new(key(&field.name)).long(flag(&field.name)).help(field.help.clone());
        arg = match &field.kind {
            Kind::Boolean => arg.num_args(0..=1).default_missing_value("true").value_name("true|false"),
            Kind::List(inner) if **inner == Kind::Integer => arg.action(ArgAction::Append).value_delimiter(',').value_name("N"),
            Kind::List(_) => arg.action(ArgAction::Append).value_name("VALUE"),
            Kind::Integer => arg.value_name("N").allow_negative_numbers(true),
            Kind::Text => arg.value_name("TEXT"),
            Kind::Json => arg.value_name("JSON"),
        };
        command = command.arg(arg);
    }
    command
}

/// What a group of commands is about, for the help
fn group_about(words: &str) -> &'static str {
    match words {
        "access" => "Who has access to items",
        "access restriction" => "Restricted folders",
        "activity" => "The activity log of spaces you manage",
        "buckets" => "Folders published as S3 buckets",
        "buckets keys" => "Access keys of S3 buckets",
        "buckets options" => "How S3 buckets are reached",
        "directory" => "People and groups access can be given to",
        "ftp-folders" => "FTP receive folders",
        "ftp-folders options" => "How FTP receive folders are reached",
        "shares" => "Share links",
        "shares access-log" => "Who opened share links",
        "auth" => "Sign in, and manage profiles",
        "cli" => "Find commands",
        "files" => "Files and folders",
        "files archive" => "ZIP files",
        "files content" => "What a file holds",
        "files favorites" => "Your favorites",
        "files folders" => "Folders",
        "files pdf" => "PDF files",
        "files recent" => "Files opened or changed lately",
        "files shared" => "What others shared with you",
        "files tags" => "The tags on items",
        "files text" => "The text read from files for search inside them",
        "files uploads" => "Uploads in progress",
        "files versions" => "Earlier versions of a file",
        "jobs" => "Long tasks",
        "approvals" => "What waits for your approval in the browser",
        "smart-folders" => "Saved searches",
        "smart-folders items" => "What a saved search finds",
        "spaces" => "The spaces you can open",
        "tags" => "Your tags",
        "tags items" => "The items with a tag",
        "trash" => "What was moved to the trash",
        // Reading the Control panel (administrators, with admin.read)
        "access-review" => "Who can open what, and what is shared (administrators)",
        "alerts" => "Alerts to administrators",
        "backups" => "Backups of the spaces (administrators)",
        "backups database" => "Copies of the database",
        "backups policies" => "Backup schedules",
        "backups snapshots" => "What backups hold",
        "content-search" => "Searching inside files (administrators)",
        "dashboard" => "The server's status (administrators)",
        "groups" => "Groups of accounts (administrators)",
        "holds" => "Legal holds (administrators)",
        "holds items" => "What legal holds keep",
        "logs" => "Sign-ins and errors (administrators)",
        "logs archive" => "Archives of old log entries",
        "logs errors" => "The errors the server recorded",
        "logs settings" => "How long logs are kept",
        "logs sign-ins" => "Sign-ins",
        "moves" => "Moves of spaces between storage locations (administrators)",
        "replicas" => "Replicas of the spaces (administrators)",
        "settings" => "The site settings (administrators)",
        "settings directory" => "The directory (LDAP) accounts come from",
        "settings email" => "The email server",
        "settings ftp" => "The FTP service",
        "settings monitoring" => "Monitoring",
        "settings s3" => "The S3 service",
        "settings sftp" => "The SFTP service",
        "settings sso" => "Single sign-on",
        "spaces all" => "Every space on the server (administrators)",
        "storage" => "Storage locations (administrators)",
        "storage objects" => "What a storage location keeps",
        "storage spaces" => "The spaces kept on a storage location",
        "storage unused" => "Stored objects nothing uses",
        "usage" => "How much storage is used (administrators)",
        "usage history" => "Storage use over time",
        "users" => "Accounts (administrators)",
        "users sessions" => "The devices an account is signed in on",
        "webhooks" => "File webhooks (administrators)",
        // Changing the Control panel (administrators, with admin.users, admin.spaces, admin.storage or admin.settings)
        "access-review reminder" => "Reminders to review access",
        "backups copies" => "One-time copies of a storage location",
        "backups jobs" => "Backups running now",
        "backups sets" => "Backups and their snapshots",
        "branding" => "The site's name, colours and sign-in page (administrators)",
        "branding background" => "The background of the sign-in page",
        "branding logo" => "The logo",
        "moves settings" => "How many moves run at the same time",
        "replicas jobs" => "Replica copies running now",
        "storage default" => "The storage location new spaces go to",
        "usage thresholds" => "When storage use raises an alert",
        "users personal-space" => "An account's My files",
        _ => "",
    }
}

#[derive(Default)]
struct Group {
    groups: BTreeMap<String, Group>,
    commands: BTreeMap<String, Command>,
}

impl Group {
    fn put(&mut self, words: &[String], command: Command) {
        match words {
            [name] => {
                // Commands written by hand are put first, and stay
                self.commands.entry(name.clone()).or_insert(command);
            }
            [group, rest @ ..] => self.groups.entry(group.clone()).or_default().put(rest, command),
            [] => {}
        }
    }

    fn into_commands(self, above: &str) -> Vec<Command> {
        let mut commands: BTreeMap<String, Command> = self.commands;
        for (name, group) in self.groups {
            // (a description may name a command and a group alike: the command stays)
            commands.entry(name.clone()).or_insert_with(|| {
                let words = format!("{above}{name}");
                let below = group.into_commands(&format!("{words} "));
                Command::new(name).about(group_about(&words)).subcommand_required(true).arg_required_else_help(true).subcommands(below)
            });
        }
        commands.into_values().collect()
    }
}

fn item(name: &'static str) -> Arg {
    Arg::new(name)
}

fn own() -> Vec<(Vec<&'static str>, Command)> {
    let name = || item("name").value_name("NAME").required(true);
    let folder = || item("folder").value_name("DIR").help("The folder (this one when left out)");
    let server = || Arg::new("server").long("server").value_name("URL").help("The server's address, https://…");
    let no_token = || Arg::new("no-token").long("no-token").action(ArgAction::SetTrue).help("Single-user mode on this computer: no token");
    let keyring =
        || Arg::new("use-keyring").long("use-keyring").action(ArgAction::SetTrue).conflicts_with("no-token").help("Keep the token in the system's keychain");
    let no_keyring = || {
        Arg::new("no-use-keyring").long("no-use-keyring").action(ArgAction::SetTrue).conflicts_with("use-keyring").help("Keep the token in the configuration file")
    };
    let with_token = || {
        Arg::new("with-token")
            .long("with-token")
            .action(ArgAction::SetTrue)
            .conflicts_with("no-token")
            .help("Paste an API token made in the web interface, instead of approving in the browser")
    };
    let no_browser = || Arg::new("no-browser").long("no-browser").action(ArgAction::SetTrue).help("Only print the address to approve at; don't open a browser");
    vec![
        (
            vec!["auth", "login"],
            Command::new("login")
                .about("Sign in: approve in the browser, or paste an API token")
                .arg(server())
                .arg(no_token())
                .arg(with_token())
                .arg(no_browser())
                .arg(keyring())
                .arg(no_keyring()),
        ),
        (
            vec!["auth", "create"],
            Command::new("create")
                .about("Make another profile and sign it in")
                .arg(name())
                .arg(server().required(true))
                .arg(no_token())
                .arg(with_token())
                .arg(no_browser())
                .arg(keyring())
                .arg(no_keyring()),
        ),
        (vec!["auth", "activate"], Command::new("activate").about("Use a profile in a folder and the folders in it").arg(name()).arg(folder())),
        (vec!["auth", "deactivate"], Command::new("deactivate").about("Stop using a profile in a folder").arg(folder())),
        (vec!["auth", "delete"], Command::new("delete").about("Remove a profile").arg(name())),
        (vec!["auth", "list"], Command::new("list").about("List the profiles")),
        (vec!["auth", "whoami"], Command::new("whoami").about("Tell who a command would be signed in as")),
        (vec!["auth", "logout"], Command::new("logout").about("Forget a profile's token on this computer")),
        (vec!["cli", "search"], Command::new("search").about("Find the command for a task").arg(Arg::new("task").value_name("TASK").required(true).num_args(1..))),
        (
            vec!["schema"],
            Command::new("schema")
                .about("Describe a command: what it reads, answers and needs")
                .arg(Arg::new("words").value_name("COMMAND").required(true).num_args(1..)),
        ),
        (vec!["version"], Command::new("version").about("The versions of tfile and of the server")),
        (
            vec!["mcp"],
            Command::new("mcp")
                .about("Serve MCP on stdin and stdout: a local server for AI tools, with the tools search, read and execute")
                .after_help("Add it to an MCP client as the command `tfile mcp` (Claude Code: claude mcp add thirtyfile -- tfile mcp).\nIt works with the profile in use, as every command does: --profile, THIRTYFILE_URL and THIRTYFILE_TOKEN choose another."),
        ),
        (
            vec!["complete"],
            Command::new("complete")
                .about("Print the completion script of a shell, for the commands of the profile's server")
                .arg(Arg::new("shell").value_name("SHELL").required(true).value_parser(clap::value_parser!(clap_complete::Shell))),
        ),
        (vec!["jobs", "wait"], Command::new("wait").about("Wait for a long task to end").arg(Arg::new("id").value_name("ID").required(true))),
        (
            vec!["approvals", "wait"],
            Command::new("wait").about("Wait until an approval is answered in the browser, and print what it did").arg(Arg::new("id").value_name("ID").required(true)),
        ),
        (
            vec!["files", "download"],
            Command::new("download").about("Download a file, or a folder as a ZIP file").arg(Arg::new("item").value_name("ITEM").required(true)),
        ),
        (
            vec!["files", "upload"],
            Command::new("upload")
                .about("Upload files or folders into a folder; run it again to go on after it stopped")
                .override_usage("tfile files upload <FILE or FOLDER>... <FOLDER> [OPTIONS]")
                .arg(Arg::new("arguments").value_name("ARGUMENTS").num_args(0..).help("<FILE or FOLDER>... <FOLDER>")),
        ),
    ]
}

/// Every command written by hand, for `cli search`
pub fn own_summaries() -> Vec<(String, String)> {
    own().into_iter().map(|(words, command)| (words.join(" "), command.get_about().map(ToString::to_string).unwrap_or_default())).collect()
}

pub fn build(spec: &Spec) -> Command {
    let mut top = Group::default();
    for (words, command) in own() {
        let words: Vec<String> = words.into_iter().map(str::to_string).collect();
        top.put(&words, command);
    }
    for op in &spec.operations {
        top.put(&op.command, generated(op));
    }
    let value = |name: &'static str, value: &'static str, help: &'static str| Arg::new(name).long(name).value_name(value).help(help).global(true);
    let switch = |name: &'static str, help: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue).help(help).global(true);
    Command::new("tfile")
        // (the same in usage lines on every system)
        .bin_name("tfile")
        .about("The command line of ThirtyFile")
        .after_help("Find a command: tfile cli search \"<task>\". Describe it: tfile schema <command>.\nItems are named by path (\"/My files/a.txt\", or relative to --space) or id:<id>. Results are JSON.")
        .version(VERSION)
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommands(top.into_commands(""))
        .arg(value("profile", "NAME", "The profile to use"))
        .arg(value("space", "NAME", "The space relative paths start in").short('s'))
        .arg(switch("json", "Results are always JSON; accepted for scripts that ask"))
        .arg(value("body", "JSON|@FILE|-", "The whole request body"))
        .arg(switch("dry-run", "Show the request without sending anything"))
        .arg(switch("force", "Agree to a change that takes something away, without being asked"))
        .arg(value("limit", "N", "Items on a page of a list (50)").value_parser(clap::value_parser!(u32).range(1..=1000)))
        .arg(value("cursor", "CURSOR", "Continue a list from its \"next\""))
        .arg(switch("all", "Every page of a list").conflicts_with("cursor"))
        .arg(switch("wait", "Wait for long tasks (the default)").conflicts_with("no-wait"))
        .arg(switch("no-wait", "Answer with a long task right away"))
        .arg(value("timeout", "SECONDS", "How long to wait (600)").value_parser(clap::value_parser!(u64)))
        .arg(value("if-version", "VERSION", "Only if the file is still this version (its updated_at)"))
        .arg(value("on-conflict", "CHOICE", "When the name is taken").value_parser(PossibleValuesParser::new(["fail", "keep", "replace"])))
        .arg(value("output", "FILE|DIR|-", "Where a download goes").short('o'))
        .arg(switch("quiet", "No messages besides results and errors"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shell_completes_the_commands() {
        let spec = Spec::built_in();
        for shell in
            [clap_complete::Shell::Bash, clap_complete::Shell::Zsh, clap_complete::Shell::Fish, clap_complete::Shell::PowerShell, clap_complete::Shell::Elvish]
        {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut build(&spec), "tfile", &mut script);
            let script = String::from_utf8(script).unwrap();
            for word in ["upload", "on-conflict", "complete"] {
                assert!(script.contains(word), "{shell}: no {word}");
            }
            // (the scripts of PowerShell and elvish offer no values)
            assert!(matches!(shell, clap_complete::Shell::PowerShell | clap_complete::Shell::Elvish) || script.contains("replace"), "{shell}: no values");
        }
    }

    #[test]
    fn the_syntax_of_every_command_is_sound() {
        let spec = Spec::built_in();
        build(&spec).debug_assert();
        // Every operation of the description has a command, and every group says what it is about
        for op in &spec.operations {
            let mut command = build(&spec);
            for word in &op.command {
                command = command.find_subcommand(word).unwrap_or_else(|| panic!("no command {:?}", op.command)).clone();
                assert!(command.get_about().is_some_and(|a| !a.to_string().is_empty()), "describe the group in {:?} (group_about)", op.command);
            }
        }
    }

    #[test]
    fn flags_take_the_fields_names_without_clashing_with_the_shared_ones() {
        assert_eq!(flag("min_size"), "min-size");
        assert_eq!(flag("version"), "field-version");
        assert_eq!(flag("limit"), "field-limit");
        let spec = Spec::built_in();
        let matches = build(&spec).try_get_matches_from(["tfile", "files", "search", "report", "--min-size", "10", "--content", "--ext", "pdf,docx"]).unwrap();
        let (_, matches) = matches.subcommand().unwrap();
        let (_, matches) = matches.subcommand().unwrap();
        assert_eq!(matches.get_one::<String>(&key("content")).unwrap(), "true");
        assert_eq!(matches.get_one::<String>(&key("min_size")).unwrap(), "10");
    }
}
