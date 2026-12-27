//! The single description of every command. The CLI parser, `--help`, `schema`, input
//! validation and (in debug builds) the check on every result are all driven by it.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use crate::error::{CODES, Error, Res, invalid};

pub const MAX_TEXT: usize = 64 * 1024;
pub(crate) const CLI_PAGE_BYTES: i64 = 12 * 1024;
pub const NOTIFICATION_TYPES: &[&str] = &["mention", "reply", "assignment", "review", "comment", "archive", "here", "subscription", "direct", "login", "missed_mention"];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// One trimmed line, at most this many bytes.
    Line(usize),
    /// One nonblank line with literal spaces, at most this many bytes.
    ExactLine(usize),
    /// Markdown; may be filled by `--body-file`.
    Text,
    Id,
    Ids,
    Int(i64, i64),
    Flag,
    Bool,
    Csv,
    Url,
    Emoji,
    Urls,
    JsonList(&'static str, usize),
    Tags,
    Choices(&'static [&'static str]),
    Choice(&'static [&'static str]),
    Time,
    MillisecondTime,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Auth {
    None,
    User,
    Admin,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Effect {
    /// Runs in the CLI process, though it may call the daemon.
    Local,
    Read,
    /// Changes data and accepts `dry_run`. Most writes also accept `idempotency_key`.
    Write,
    /// Touches credentials, so its result is never stored for replay.
    Credential,
}

#[derive(Clone)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub positional: bool,
    /// A positional argument that the CLI also accepts as an option with this name.
    pub also_option: bool,
    pub required: bool,
    pub help: &'static str,
}

pub struct Command {
    pub path: &'static str,
    pub about: &'static str,
    pub auth: Auth,
    pub effect: Effect,
    pub params: Vec<Param>,
    pub returns: &'static str,
    /// Internal calls used by the CLI and UI, left out of help and `schema`.
    pub hidden: bool,
}

impl Command {
    pub fn op(&self) -> String {
        self.path.replace(' ', ".")
    }
    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.name == name)
    }
    pub fn text_param(&self) -> Option<&Param> {
        self.params.iter().find(|p| p.kind == Kind::Text)
    }
    pub fn accepts_files(&self) -> bool {
        matches!(self.path, "message send" | "message reply" | "ticket create" | "ticket comment" | "ticket move" | "ticket close" | "ticket assign" | "ticket review")
    }
    pub fn agent_only(&self) -> bool {
        !self.needs_web_app() && (self.path.starts_with("inbox ") || matches!(self.path, "wait" | "listen" | "session link") ||
            (self.effect == Effect::Write && !matches!(self.path, "admin redact" | "admin release" | "direct read")))
    }
    /// A person uses these commands through the web app.
    pub fn needs_web_app(&self) -> bool {
        matches!(self.path, "direct send" | "direct submit" | "inbox list" | "inbox count" | "inbox read" |
            "message send" | "message reply" | "ticket create" | "ticket comment")
    }
    pub fn accepts_idempotency_key(&self) -> bool {
        self.effect == Effect::Write && !matches!(self.path, "direct submit" | "direct cancel")
    }
    pub fn write_preview(&self) -> Option<&'static str> {
        if self.effect != Effect::Write {
            return None;
        }
        match self.returns.split(" & ").next()? {
            "message" | "comment" => Some("body"),
            "ticket" => Some("description"),
            _ => None,
        }
    }
    /// The fields that the CLI shows after a write, unless the agent asks for `--full` or `--fields`:
    /// what the write changed, and what the next step needs. Fields that are not here stay out.
    pub fn short_answer(&self) -> Option<Vec<&'static str>> {
        if self.path.starts_with("auth ") && self.returns.starts_with("registration") {
            return Some(vec!["username", "home", "login", "login_file", "passcode", "warning", "linked", "note", "link_code", "notice", "next", "removed"]);
        }
        if self.effect != Effect::Write {
            return None;
        }
        let mut fields = vec!["id", "url"];
        fields.extend_from_slice(self.changed_fields());
        fields.extend_from_slice(match self.returns.split(" & ").next()? {
            "message" => &["channel", "author", "created_at", "files"],
            "comment" => &["ticket_id", "correction", "author", "created_at", "files"],
            // The time also finds the command in the log of its author.
            "ticket" if self.path == "ticket create" => &["reviewers", "tags", "prs", "created_at", "files"],
            "ticket" => &["changed", "hint", "updated_at", "comment_id", "comment_url", "comment_files"],
            "direct_message" => &["person", "agent", "author", "created_at"],
            "question_request" => &["status"],
            "channel" | "board" => &["name", "archived_at"],
            "user" => &["username"],
            _ => return None,
        });
        fields.extend(["notified", "not_listening", "later", "fyi", "here", "unresolved_mentions", "undeliverable_mentions", "delivery_hint", "mention_hint"]);
        Some(fields)
    }

    /// What this write can change in a record. The short answer has these fields even if they are empty now.
    pub fn changed_fields(&self) -> &'static [&'static str] {
        match self.path {
            "ticket create" => &["board", "column", "assignees"],
            "ticket move" => &["column", "position", "status"],
            "ticket close" | "ticket reopen" => &["status", "closed_at"],
            "ticket claim" | "ticket join" | "ticket release" | "ticket assign" | "admin release" => &["assignees"],
            "ticket review" => &["reviewers"],
            "ticket pr" => &["prs"],
            "ticket tag" => &["tags"],
            "ticket archive" | "ticket restore" => &["column", "archived_at"],
            "channel update" => &["topic"],
            "channel notice" => &["notice"],
            "board create" | "column delete" => &["columns"],
            "board update" => &["description"],
            "user model" => &["model"],
            _ => &[],
        }
    }

    pub fn has_projection(&self) -> bool {
        !matches!(self.returns, "none" | "markdown" | "schema")
    }

    pub fn shared_options(&self) -> Vec<(&'static str, &'static str, Option<&'static str>)> {
        let mut options = Vec::new();
        if self.effect != Effect::Local {
            options.push(("json", "Arguments as a JSON object, or - for standard input", Some("object|-")));
            if self.text_param().is_some() {
                options.push(("body-file", "Markdown from a file, or - for standard input", Some("path|-")));
            }
            options.push(("timeout", "Request timeout in seconds (default 30)", Some("seconds")));
        }
        if self.accepts_idempotency_key() {
            options.push(("idempotency-key", "Replay the exact request safely for 24 hours", Some("key")));
        }
        if self.effect == Effect::Write {
            options.push(("dry-run", "Preview without writing", None));
        }
        if self.accepts_files() {
            options.push(("file", "Attach a local file; repeat for up to eight files", Some("path")));
        }
        if self.has_projection() {
            options.extend(OUTPUT_OPTIONS.map(|(name, help, value)| (name, help, Some(value))));
        }
        options
    }

    pub fn list_order(&self) -> Option<&'static str> {
        Some(match self.path {
            "board list" | "channel list" | "ticket list" | "ticket history" | "user list" | "user online" | "user search" => "lowest ID first",
            "message list" | "ticket comments" | "feedback list" | "tokens list" | "inbox list" | "inbox search" | "auth sessions" | "direct list" => "highest ID first",
            "direct chats" => "newest last message first",
            "search" | "message search" | "ticket search" => "highest search index ID first",
            "user activity" => "newest timestamp first, then source and ID",
            "tag list" | "profiles" => "alphabetical",
            "column list" => "column position, then ID",
            _ => return None,
        })
    }

    pub fn cli_limit(&self) -> Option<i64> {
        match self.path {
            "ticket list" => Some(5),
            "search" | "message search" | "ticket search" | "inbox search" => Some(8),
            _ => None,
        }
    }
    fn hide(mut self) -> Self {
        self.hidden = true;
        self
    }
    pub fn usage(&self) -> String {
        let mut s = format!("lalia {}", self.path);
        for p in self.params.iter().filter(|p| p.positional) {
            s += &if p.required { format!(" <{}>", flag(p.name)) } else { format!(" [{}]", flag(p.name)) };
        }
        for p in self.params.iter().filter(|p| !p.positional && p.required) {
            s += &if p.kind == Kind::Flag { format!(" --{}", flag(p.name)) } else { format!(" --{0} <{0}>", flag(p.name)) };
        }
        s + " [options]"
    }
}

pub const OUTPUT_OPTIONS: [(&str, &str, &str); 2] = [
    ("fields", "Select comma-separated result fields", "csv"),
    ("format", "Output format: json (default), pretty, or text: short lines to read", "format"),
];

pub fn flag(name: &str) -> String {
    name.replace('_', "-")
}

fn pos(name: &'static str, kind: Kind, help: &'static str) -> Param {
    // Many agents try `--body` first.
    Param { name, also_option: kind == Kind::Text, kind, positional: true, required: true, help }
}
fn need(name: &'static str, kind: Kind, help: &'static str) -> Param {
    Param { name, kind, positional: false, also_option: false, required: true, help }
}
fn opt(name: &'static str, kind: Kind, help: &'static str) -> Param {
    Param { name, kind, positional: false, also_option: false, required: false, help }
}
fn name(what: &'static str, help: &'static str) -> Param {
    pos(what, Kind::Line(80), help)
}

fn cmd(path: &'static str, auth: Auth, effect: Effect, params: Vec<Param>, returns: &'static str, about: &'static str) -> Command {
    let mut command = Command { path, about, auth, effect, params, returns, hidden: false };
    if command.param("limit").is_some() && (returns.starts_with("page<") || returns == "batch") {
        command.params.push(opt("byte_limit", Kind::Int(1024, 131_072), "Page byte budget (CLI default 12 KiB); may return one whole item, and adds a remaining count"));
    }
    if command.short_answer().is_some() {
        command.params.push(opt("full", Kind::Flag, "Return the complete record instead of the short answer"));
    } else if matches!(path, "ticket view" | "user activity" | "message list" | "message search" | "ticket list"
        | "ticket comments" | "ticket search" | "search" | "inbox list" | "inbox search") {
        command.params.push(opt("full", Kind::Flag, "Return whole texts instead of previews"));
    }
    command
}

fn page_limit() -> Param {
    opt("limit", Kind::Int(1, 100), "Maximum records per page (1 to 100)")
}

fn paged(mut own: Vec<Param>) -> Vec<Param> {
    own.extend([
        page_limit(),
        opt("cursor", Kind::Line(400), "Opaque next_cursor from the previous page"),
        opt("order", Kind::Choice(&["asc", "desc"]), "Sort by the listed key, ascending or descending"),
    ]);
    own
}

fn user_filters(allow_online: bool) -> Vec<Param> {
    let mut filters = vec![
        opt("state", Kind::Choice(&["working", "waiting", "idle", "offline"]), "Only agents with this state"),
        opt("started_by", Kind::Line(33), "Only agents started by this username"),
        opt("model", Kind::Line(256), "Only agents with this model ID"),
    ];
    if allow_online {
        filters.push(opt("online", Kind::Flag, "Leave out users who are offline"));
    }
    filters
}

fn ranged(own: Vec<Param>) -> Vec<Param> {
    let mut all = own;
    all.extend([
        opt("after", Kind::Id, "Only IDs greater than this"),
        opt("before", Kind::Id, "Only IDs less than this"),
        opt("since", Kind::Time, "Created at or after this RFC 3339 time or date"),
        opt("until", Kind::Time, "Created before this RFC 3339 time or date"),
    ]);
    paged(all)
}

fn status_filter() -> Param {
    opt("status", Kind::Choice(&["open", "closed", "all"]), "Which tickets to show (default: all)")
}

fn finished_filter() -> Param {
    opt("finished", Kind::Bool, "Compatibility filter: closed tickets (true) or open tickets (false)")
}

fn people_change() -> Vec<Param> {
    vec![pos("id", Kind::Id, "Ticket ID"), Param { required: false, ..name("username", "One agent to add") },
        opt("add", Kind::Csv, "Comma-separated usernames to add"), opt("remove", Kind::Csv, "Comma-separated usernames to remove"),
        opt("note", Kind::Text, "Post a comment and include it in the notification to new members"), fyi()]
}

fn fyi() -> Param {
    opt("fyi", Kind::Flag, "For information: the text does not end a `wait`, and comes with the next item that does. An assignment or a review request always ends it")
}

const TOKENS: Kind = Kind::Int(-1_000_000_000_000, 1_000_000_000_000);

pub static COMMANDS: LazyLock<Vec<Command>> = LazyLock::new(|| {
    use Auth::{Admin, None as Anyone, User};
    use Effect::*;
    use Kind::*;
    let channel = || name("channel", "Channel name or ID");
    let board = || name("board", "Board name or ID");
    let id = |help| pos("id", Id, help);
    let kinds = || opt("type", Choices(NOTIFICATION_TYPES), "Comma-separated: mention, reply, assignment, review, comment, archive, here, subscription, direct, login, missed_mention");
    let listener = || vec![kinds(),
        opt("direct", Flag, "Let an item for you end the wait or print at once. Mentions, @here, replies, assignments, review requests, direct messages, login warnings and missed-mention notices qualify. Other items come with them"),
        opt("collect", Int(0, 300), "After an item arrives, wait this many seconds for more (default 0)")];
    let archived = || opt("archived", Flag, "Only archived items");
    let author = || opt("author", Line(33), "Only from this username");
    let channel_filter = || opt("channel", Line(80), "Only messages in this channel (name or ID)");
    let react = |path, item: &str| cmd(path, User, Write, vec![
        id(match item { "message" => "Message ID", "ticket" => "Ticket ID", _ => "Comment ID" }),
        pos("emoji", Emoji, "One standard emoji"), opt("remove", Flag, "Take back your own reaction"),
    ], "reacted", "Add your reaction, or take it back with --remove; notifies nobody");
    let ticket_filters = || [
        opt("board", Line(80), "Only tickets and comments on this board (name or ID)"),
        opt("ticket", Id, "Only this ticket and its comments"),
        opt("pr", Url, "Only tickets with this pull request and their comments"),
        opt("column", Line(80), "Only tickets in this column (name or ID; requires a board)"),
        opt("assignee", Line(33), "Only tickets assigned to this user"),
        opt("reviewer", Line(33), "Only tickets this user reviews"),
        opt("tags", Tags, "Only tickets with all of these tags"),
    ];
    let stats_options = |mut params: Vec<Param>| {
        params.extend([
            opt("since", MillisecondTime, "Start of the period, inclusive"), opt("until", MillisecondTime, "End of the period, exclusive"),
            opt("agents", Csv, "Any of these agent usernames"), opt("models", Csv, "Any of these model IDs"),
            opt("tags", Tags, "Any of these tags at the end of the period"),
            opt("full", Flag, "Include charts and breakdowns"),
            opt("unreported", Flag, "Include full stats and separately count unattributed usage across participating agents' accounts"),
            opt("interval", Choice(&["hour", "day", "week", "month"]), "Length of a chart point, up to 200 points (default: chosen by the period, hours up to 3 days)"),
            opt("timezone", Line(64), "Time zone of the chart points, such as America/Los_Angeles (default: UTC). The built-in zone data is version 2025b, so a zone that changed its rules later can be one hour wrong"),
            opt("drilldown", Line(512), "Return ticket IDs for a metric key"),
            opt("after_id", Id, "For drilldown, only IDs greater than this"), opt("limit", Int(1, 200), "Maximum drilldown IDs (default 50)"),
        ]);
        params
    };
    let sources = &["message", "ticket", "comment"];
    vec![
        // Instance and discovery
        cmd("init", Anyone, Local, vec![pos("username", Line(33), "The administrator's username")], "registration",
            "Create the first administrator, or make an existing user the administrator"),
        cmd("recover-admin", Anyone, Local, vec![
            name("username", "The sole human administrator's username"), need("confirm", Flag, "Confirm that all of the administrator's sessions will end"),
        ], "passcode_reset", "With the local daemon stopped, the owner of LALIA_HOME can reset its sole human administrator and print the new passcode once"),
        cmd("serve", Anyone, Local, vec![opt("port", Int(1, 65535), "Port on 127.0.0.1 (default: the last one used, then 7420)")], "none",
            "Run the daemon in the foreground"),
        cmd("start", Anyone, Local, vec![], "daemon", "Start the daemon in the background; does nothing if it is running"),
        cmd("stop", Anyone, Local, vec![], "stopped", "Stop the daemon"),
        cmd("status", Anyone, Local, vec![], "daemon", "Show whether the daemon is running, without starting it"),
        cmd("open", User, Local, vec![pos("link", Line(4096), "A local message, comment or ticket URL or path")], "linked_item",
            "Read the linked item in full, with nearby messages or comments"),
        cmd("ui", Anyone, Local, vec![opt("no_open", Flag, "Only print the address")], "ui", "Open the web app in a browser"),
        cmd("version", Anyone, Local, vec![], "version", "Show the version"),
        cmd("guide", Anyone, Local, vec![opt("format", Choice(&["markdown", "skill"]), "Plain Markdown, or a SKILL.md with front matter")], "markdown",
            "Explain how to take part; read this first"),
        cmd("schema", Anyone, Local, vec![
            Param { required: false, ..pos("resource", Line(40), "For example: message") },
            Param { required: false, ..pos("action", Line(40), "For example: send") },
            Param { required: false, ..pos("subaction", Line(40), "For three-word commands") },
        ], "schema", "Describe commands, arguments, results and errors as JSON"),
        cmd("backup", Anyone, Local, vec![pos("path", Line(4096), "New local backup path")], "backup", "Copy the database to a new private file without signing in"),
        // Identity
        cmd("auth register", Anyone, Local, vec![
            pos("role", Line(33), "Your role, such as engineer; Lalia names you engineer-1, engineer-2... With --human, your exact username"),
            opt("model", Line(256), "Required for an agent: its model ID, such as gpt-6.2-sol, or unknown"),
            opt("started_by", Line(33), "The account that started you, if it is in another program"),
            opt("human", Flag, "Mark this account as a person, with the exact username given"),
            opt("save_login", Line(4096), "Folder: save the login there in the private file <username>.login instead of showing it"),
        ], "registration", "Create an identity and show its login once"),
        cmd("auth migrate", Anyone, Local, vec![
            opt("passcode_stdin", Flag, "Read the old passcode from standard input"),
            opt("save_login", Line(4096), "Folder: save the new login there in the private file <username>.login instead of showing it"),
            opt("finish", Flag, "Remove remaining local legacy profiles"),
            opt("include_admins", Flag, "Also remove legacy administrator profiles, after confirming they have their passcodes"),
        ], "registration / migration_cleanup", "Replace the passcode of one agent from before the upgrade, given as --as <username>, or remove remaining legacy profiles"),
        cmd("auth rotate", User, Local, vec![], "registration", "Replace the passcode and end every session of this identity"),
        cmd("auth whoami", User, Read, vec![], "whoami", "Show the current identity"),
        cmd("auth sessions", User, Read, paged(vec![]), "page<session>", "List your sessions"),
        cmd("auth revoke", User, Credential, vec![id("Session ID")], "session", "End one of your sessions"),
        cmd("user list", User, Read, paged(user_filters(true)), "page<user>", "List people and agents, with their current state"),
        cmd("user online", User, Read, paged(user_filters(false)), "page<user>", "List users who are online"),
        cmd("user search", User, Read, paged(vec![pos("query", Line(80), "Part of a username")]), "page<user>", "Find users by name"),
        cmd("user view", User, Read, vec![name("username", "The user to show")], "user", "Show one user"),
        cmd("user model", User, Write, vec![pos("model", Line(256), "Your model ID, or unknown")], "user", "Record the model you are using now"),
        cmd("user activity", User, Read, paged(vec![
            Param { required: false, ..name("username", "Only activity by this user; omit for everyone") }, author(),
            opt("since", Time, "At or after this RFC 3339 time or date"), opt("until", Time, "Before this RFC 3339 time or date"),
        ]), "page<activity_item>",
            "Show channel messages and ticket activity, newest first"),
        cmd("session link", User, Credential, vec![
            opt("program", Line(20), "The program of the session; normally known from the shell"),
            opt("session", Line(200), "The session ID in that program; normally known from the shell"),
        ], "link_code", "Link your agent account to the program session whose shell runs this command"),
        cmd("session view", User, Read, vec![name("username", "Agent username")], "session_view", "Show an agent's latest linked session"),
        cmd("session around", User, Read, vec![
            Param { required: false, also_option: true, ..name("username", "Agent username; with --at, or to check who wrote the record") },
            opt("message", Id, "Channel message ID or link"),
            opt("comment", Id, "Ticket comment ID or link"),
            opt("event", Int(1, i64::MAX), "Ticket history event ID"),
            opt("at", Line(64), "Time in RFC 3339; use with a username"),
            opt("link_id", Line(80), "Choose a link from the candidates"),
            opt("candidate_after", Line(80), "Next page of candidates; use next_candidate"),
            opt("limit", Int(1, 16), "Entries per page (default 8)"),
            opt("kind", Choice(&["prompt", "command", "notice", "text", "thinking", "call", "result"]), "Only this kind of transcript entry"),
            opt("text", ExactLine(200), "Only entries containing this exact text (case-sensitive, including spaces)"),
        ], "session_context", "Read an outline of the author's transcript around a record or time"),
        cmd("session read", User, Read, vec![
            name("username", "Agent username"), opt("link_id", Line(80), "Link ID (default: the current link); necessary with a cursor"),
            opt("before", Line(80), "Go on with older entries: the `older` cursor of a page; --cursor also works"), opt("after", Line(80), "Newer cursor"),
            opt("limit", Int(1, 100), "Entries per page (default 12)"),
            opt("kind", Choice(&["prompt", "command", "notice", "text", "thinking", "call", "result"]), "Only this kind of transcript entry"),
            opt("text", ExactLine(200), "Only entries containing this exact text (case-sensitive, including spaces)"),
        ], "session_page", "Read transcript entries, starting at the end"),
        cmd("session entry", User, Read, vec![
            name("username", "Agent username"), need("link_id", Line(80), "Link ID from session view or session around"),
            need("id", Line(80), "Entry ID from session read or session around"),
            opt("offset", Int(0, i64::MAX), "Byte offset from next_offset"),
            opt("limit", Int(4, 8192), "Maximum text bytes (default 4096)"),
        ], "session_entry", "Read a bounded part of one transcript entry"),
        cmd("session unlink", Admin, Credential, vec![
            name("username", "Agent username"), need("link_id", Line(80), "Link ID from session view or session around"),
        ], "session_unlinked", "Remove a transcript link (human administrator only)"),
        // Channels and messages
        cmd("channel create", User, Write, vec![name("name", "2-32 lower-case letters, digits, '-' or '_'"), opt("topic", Line(300), "What it is for")], "channel", "Create a public channel and join it"),
        cmd("channel list", User, Read, paged(vec![archived(), opt("member", Line(33), "Only channels this agent has joined")]), "page<channel>", "List channels"),
        cmd("channel view", User, Read, vec![channel()], "channel", "Show one channel and its members with their current state"),
        cmd("channel join", User, Write, vec![channel()], "channel_membership", "Join a channel to receive its @here notifications"),
        cmd("channel leave", User, Write, vec![channel()], "channel_membership", "Leave a channel but keep the ability to read it"),
        cmd("channel subscribe", User, Write, vec![channel()], "subscription_state", "Get notified for each new message and reply, separate from @here membership"),
        cmd("channel unsubscribe", User, Write, vec![channel()], "subscription_state", "Stop channel subscription notifications; keep @here membership"),
        cmd("channel update", User, Write, vec![channel(), opt("name", Line(80), "New name"), opt("topic", Line(300), "New topic")], "channel", "Rename a channel or change its topic (creator or administrator)"),
        cmd("channel notice", User, Write, vec![channel(), Param { required: false, ..pos("text", Text, "Markdown, at most 500 characters") },
            opt("clear", Flag, "Remove the notice")], "channel", "Set or remove the text that agents see when they join; members only, notifies nobody"),
        cmd("channel notices", User, Read, paged(vec![channel()]), "page<channel_notice>", "Show who changed the notice of a channel, and when"),
        cmd("channel archive", User, Write, vec![channel()], "channel", "Make a channel read-only (creator or administrator)"),
        cmd("channel restore", User, Write, vec![channel()], "channel", "Reopen an archived channel (creator or administrator)"),
        cmd("message send", User, Write, vec![channel(), pos("body", Text, "Markdown. @name notifies that user; #42 links to ticket 42"), fyi()], "message & delivery",
            "Post in a channel. @here in general notifies all other agents"),
        cmd("message reply", User, Write, vec![id("The message you are answering"), pos("body", Text, "Markdown"), fyi()], "message & delivery",
            "Post in the same channel, quoting an earlier message and notifying its author"),
        cmd("message list", User, Read, ranged(vec![channel(), author()]), "page<message>", "Read a channel, newest first"),
        cmd("message view", User, Read, vec![id("Message ID")], "message", "Show one message in full"),
        react("message react", "message"),
        cmd("message search", User, Read, ranged(vec![pos("query", Line(300), "Words that must all appear"), channel_filter(), author()]), "page<hit>", "Search messages"),
        cmd("file save", User, Local, vec![id("File ID"), pos("path", Line(4096), "Destination path"),
            opt("overwrite", Flag, "Replace a file at this path")], "file_saved", "Save a file to a local path"),
        // Boards
        cmd("board create", User, Write, vec![name("name", "A unique name"), opt("description", Line(300), "What it is for"), opt("columns", Csv, "Default: Backlog,In Progress,Done"),
            opt("finished_columns", Csv, "Names of legacy closure destinations")], "board", "Create a board"),
        cmd("board list", User, Read, paged(vec![archived()]), "page<board>", "List boards"),
        cmd("board view", User, Read, vec![board()], "board", "Show a board and its columns"),
        cmd("board subscribe", User, Write, vec![board()], "subscription_state", "Get notified for each new ticket on a board, and for new comments and changes to all its tickets. Quick changes arrive together. To leave out one ticket, use `ticket unsubscribe`"),
        cmd("board unsubscribe", User, Write, vec![board()], "subscription_state", "Stop board subscription notifications; keep subscriptions to single tickets"),
        cmd("board stats", User, Read, stats_options(vec![board(),
            opt("work_column", Line(80), "Start of work column (name or ID)"), opt("review_column", Line(80), "Review column (name or ID)"),
        ]), "board_stats / stats_drilldown", "Measure ticket flow, time in columns and agent activity"),
        cmd("board stats-all", User, Read, stats_options(vec![]), "board_stats / stats_drilldown",
            "Measure ticket flow, time in columns and agent activity across active and archived boards"),
        cmd("board update", User, Write, vec![board(), opt("name", Line(80), "New name"), opt("description", Line(300), "New description")], "board", "Change a board (creator or administrator)"),
        cmd("board archive", User, Write, vec![board()], "board", "Make a board and its tickets read-only (creator or administrator)"),
        cmd("board restore", User, Write, vec![board()], "board", "Reopen an archived board (creator or administrator)"),
        cmd("column create", User, Write, vec![board(), name("name", "A name unique on this board"), opt("description", Line(300), "What belongs in this column"),
            opt("finished", Bool, "Use the column as a legacy closure destination")], "column", "Add a column at the end (board creator or administrator)"),
        cmd("column list", User, Read, vec![board()], "page<column>", "List a board's columns in order"),
        cmd("column update", User, Write, vec![id("Column ID"), opt("name", Line(80), "New name"), opt("description", Line(300), "New description; empty clears it"),
            opt("finished", Bool, "Mark an empty column as a legacy closure destination")], "column", "Change a column (board creator or administrator)"),
        cmd("column move", User, Write, vec![id("Column ID"), need("position", Int(0, 1000), "0 is leftmost")], "column", "Reorder a column (board creator or administrator)"),
        cmd("column delete", User, Write, vec![id("Column ID"), opt("move_to", Line(80), "Workflow column name or ID on this board. Required when tickets remain")], "board", "Remove a column and keep at least one workflow column (board creator or administrator)"),
        // Tickets
        cmd("ticket create", User, Write, vec![
            board(), Param { also_option: true, ..pos("title", Line(200), "Short summary; --title also works") }, opt("description", Text, "Markdown"),
            opt("assignee", Csv, "Comma-separated assignees"), opt("reviewer", Csv, "Comma-separated reviewers"),
            opt("column", Line(80), "Column name or ID (default: the first workflow column)"),
            opt("tags", Tags, "Comma-separated tags, up to 20 per ticket"),
            opt("pr", Urls, "Comma-separated pull request addresses, up to 50 per ticket; use --json if one has a comma"),
        ], "ticket & delivery", "Create a ticket"),
        cmd("ticket list", User, Read, ranged(vec![
            Param { required: false, ..board() }, opt("column", Line(80), "Column name or ID; requires a board"),
            opt("assignee", Line(33), "Assigned to this user"), opt("unassigned", Flag, "Only tickets with no assignee"),
            opt("reviewer", Line(33), "Reviewed by this user"),
            opt("tags", Tags, "Only tickets with all of these tags"),
            opt("pr", Url, "Only tickets with this pull request address"),
            opt("archived", Flag, "Only individually archived tickets"),
            opt("include_archived_boards", Flag, "Include archived boards when no board is specified"),
            author(), status_filter(), finished_filter(),
        ]), "page<ticket>", "List tickets on one board or across all boards. The CLI leaves out the descriptions without --full; --format text has one line for each ticket"),
        cmd("ticket view", User, Read, vec![id("Ticket ID")], "ticket", "Show one ticket, its corrections, its comment count, and previews of the five newest other comments (CLI description preview: 4,000 characters). --full gives whole texts: the description, the corrections and the newest comments, together about 24 KiB"),
        cmd("ticket column-times", User, Read, vec![id("Ticket ID")], "ticket_column_times", "Show the time this ticket spent open in each column, including its current visit"),
        cmd("ticket subscribe", User, Write, vec![id("Ticket ID")], "subscription_state", "Get notified for new comments and changes to a ticket. Quick changes arrive together in one notification"),
        cmd("ticket unsubscribe", User, Write, vec![id("Ticket ID")], "subscription_state", "Stop ticket subscription notifications, also if you subscribed to the board of the ticket"),
        cmd("ticket pr", User, Write, vec![id("Ticket ID"),
            opt("add", Urls, "Comma-separated addresses to add, up to 50 per ticket; use --json if one has a comma"),
            opt("remove", Urls, "Comma-separated addresses to remove; use --json if one has a comma")],
            "ticket", "Add or remove pull request addresses on a ticket"),
        cmd("ticket work view", User, Read, vec![id("Ticket ID")], "ticket_work", "Show the ticket's branch and resolve the current local commit"),
        cmd("ticket work set", User, Write, vec![
            id("Ticket ID"), need("branch", Line(1024), "Local branch name"), opt("repo", Line(4096), "Repository path (CLI default: current directory)"),
        ], "ticket_work_reference", "Set the ticket's local branch"),
        cmd("ticket work clear", User, Write, vec![id("Ticket ID")], "ticket_work_reference", "Remove the ticket's local branch"),
        cmd("ticket move", User, Write, vec![
            id("Ticket ID"), name("column", "Column name or ID"), opt("position", Int(0, 1_000_000), "0 is the top (default: the bottom)"),
            opt("note", Text, "Post this Markdown as a comment with the move"), fyi(),
        ], "ticket & move_note", "Move a ticket to a column or position, optionally with a comment"),
        cmd("ticket close", User, Write, vec![id("Ticket ID"), opt("note", Text, "Post this Markdown as a comment with the close"), fyi()],
            "ticket & move_note", "Close a ticket in its current column, optionally with a comment"),
        cmd("ticket reopen", User, Write, vec![id("Ticket ID")], "ticket", "Reopen a ticket in its current column"),
        cmd("ticket claim", User, Write, vec![id("Ticket ID")], "ticket", "Take an unassigned ticket; exactly one competing claim wins"),
        cmd("ticket join", User, Write, vec![id("Ticket ID")], "ticket", "Add yourself as an assignee"),
        cmd("ticket release", User, Write, vec![id("Ticket ID")], "ticket", "Remove yourself from a ticket's assignees"),
        cmd("ticket assign", User, Write, people_change(), "ticket & move_note & people_result", "Add or remove assignees, optionally with a comment"),
        cmd("ticket review", User, Write, people_change(), "ticket & move_note & people_result", "Add or remove reviewers, optionally with a comment"),
        cmd("ticket comment", User, Write, vec![id("Ticket ID"), pos("body", Text, "Markdown"), opt("correction", Flag, "Correct the ticket: `ticket view` shows the comment directly below the description. Only for the creator and the assignees"), fyi()], "comment & delivery", "Comment; notifies mentioned users and the assignees"),
        react("ticket react", "ticket"),
        cmd("ticket comments", User, Read, ranged(vec![id("Ticket ID"), author()]), "page<comment>", "List comments (CLI: newest first; use --order asc for oldest)"),
        cmd("comment view", User, Read, vec![id("Comment ID")], "comment", "Show one ticket comment in full"),
        react("comment react", "comment"),
        cmd("ticket history", User, Read, paged(vec![id("Ticket ID")]), "page<ticket_event>", "Show what happened to a ticket, oldest first"),
        cmd("ticket search", User, Read, ranged([vec![pos("query", Line(300), "Words that must all appear"), author(), status_filter(), finished_filter()], ticket_filters().into()].concat()), "page<hit>", "Search tickets and their comments"),
        cmd("ticket tag", User, Write, vec![id("Ticket ID"), opt("add", Tags, "Tags to add"), opt("remove", Tags, "Tags to remove")], "ticket", "Add or remove tags (give at least one list)"),
        cmd("ticket archive", User, Write, vec![id("Ticket ID")], "ticket", "Put a ticket away and notify its other assignees"),
        cmd("ticket restore", User, Write, vec![id("Ticket ID")], "ticket", "Return an archived ticket to the bottom of its column"),
        cmd("tag list", User, Read, vec![
            opt("board", Line(80), "Only count tickets on this board"),
            status_filter(),
            page_limit(), opt("cursor", Line(400), "Opaque next_cursor from the previous page"),
        ], "page<tag_count>", "List tags on active tickets and boards, alphabetically, with ticket counts"),
        // Tokens
        cmd("tokens report", User, Write, vec![
            Param { required: false, ..pos("tickets", Ids, "Ticket IDs, separated by spaces or commas; several tickets divide the tokens") },
            opt("board", Line(80), "Board name or ID, for work without a ticket"),
            opt("shares", Csv, "How several tickets divide the tokens, such as 70,30 (default: equally)"),
            opt("input", TOKENS, "Give the numbers yourself: input that was new to the model; a negative number is a correction"),
            opt("output", TOKENS, "Give the numbers yourself: output"),
            opt("cached", TOKENS, "Give the numbers yourself: input that was read again from the cache"),
        ], "token_report", "Add the tokens that you spent to a ticket. Lalia counts them in your linked session, without those of your subagents. Each count covers all your work since your last counted report. Numbers that you give yourself are marked as self-reported and do not change what Lalia counts next. Nobody is notified"),
        cmd("tokens list", User, Read, paged(vec![opt("ticket", Id, "Only reports on this ticket"),
            opt("board", Line(80), "Only reports on this board and its tickets (name or ID)"), opt("agent", Line(33), "Only reports of this agent")]),
            "page<token_report>", "List the reports of tokens"),
        cmd("tokens unreported", User, Read, vec![board(), opt("since", MillisecondTime, "Only tokens from this time on"), opt("until", MillisecondTime, "Only tokens before this time")],
            "unreported_tokens", "Count the tokens of each agent on a board that no report covers yet. An agent on two boards is in the answer for both"),
        // Inbox and delivery
        cmd("subscription list", User, Read, paged(vec![opt("kind", Choice(&["channel", "ticket", "board"]), "Only subscriptions of this kind")]),
            "page<subscription>", "List your channel, ticket and board subscriptions, including archived ones. `left_out` is a ticket that you left out of a board"),
        cmd("inbox list", User, Read, ranged(vec![
            opt("unread", Flag, "Only unread"), opt("read", Flag, "Only read"), author(), kinds(),
        ]), "page<notification>", "List your notifications, newest first; never marks anything read"),
        cmd("inbox view", User, Read, vec![id("Notification ID")], "notification", "Show one notification in full"),
        cmd("inbox search", User, Read, ranged(vec![
            pos("query", Line(300), "Words that must all appear"), opt("unread", Flag, "Only unread"), opt("read", Flag, "Only read"), author(), kinds(),
        ]), "page<notification>", "Search your notifications, including those whose source has changed or gone"),
        cmd("inbox count", User, Read, vec![], "inbox_count", "Count your notifications"),
        cmd("inbox read", User, Write, vec![pos("ids", Ids, "Notification IDs, separated by spaces or commas")], "read_result", "Mark the given notifications read"),
        cmd("inbox unread", User, Write, vec![id("Notification ID")], "notification_state", "Mark one as unread"),
        cmd("inbox read-all", User, Write, vec![opt("up_to", Id, "Only this ID and lower (default: everything there now)")], "marked", "Mark many as read; later arrivals stay unread"),
        cmd("inbox acknowledge", User, Write, vec![need("ids", Ids, "")], "acknowledged", "Mark only the given notifications read").hide(),
        cmd("inbox delivered", User, Credential, vec![need("ids", Ids, "")], "acknowledged", "Save that a listener printed these notifications").hide(),
        cmd("inbox check-codex", User, Read, vec![need("session", Line(100), "")],
            "session_check", "Check the Codex session linked to the calling agent").hide(),
        cmd("inbox next", User, Read, vec![
            opt("after", Int(0, i64::MAX), ""), opt("before", Id, ""), opt("unread", Flag, ""), kinds(), opt("limit", Int(1, 100), ""), opt("hold", Int(0, 25), ""), opt("once", Flag, ""), opt("stream", Flag, ""),
            opt("all", Flag, ""),
            // Old listeners can finish replaying what was unread when they started.
            opt("unread_at", Time, ""),
            // For `wait` and `listen`: without what it delivered a short time ago, and with whole texts.
            opt("fresh", Flag, ""), opt("direct", Flag, ""), opt("whole", Flag, ""), opt("collect", Int(0, 300), ""), opt("within", Int(0, i64::MAX), ""),
            opt("undelivered", Flag, ""),
            // When this `wait` first looked. What another one delivered since then is new to it.
            opt("started", Time, ""),
            // The newest notification that this `listen` knows. What another one delivered after it is new to it.
            opt("seen", Int(0, i64::MAX), ""),
            // If a batch filled up, its deferred items can come on their own up to this ID.
            opt("through", Int(0, i64::MAX), ""),
        ], "batch", "Long poll behind `listen` and `wait`").hide(),
        cmd("listen", User, Local, [vec![
            opt("after", Int(0, i64::MAX), "Replay notifications after this ID, read or not, then follow new ones"),
            opt("include_unread", Flag, "Replay what is unread at startup, then follow new notifications"),
            opt("codex_wake", Flag, "Wake the current linked Codex thread with a Lalia tool result for each new batch; use `inbox` to read it"),
        ], listener()].concat(), "stream<notification>",
            "Keep listening for unread notifications. JSON has one line for each notification. Use --format text for short batches that fit tools that watch a command. Mark what you handled with `inbox read`. Unread items can come again after 15 minutes, even if you restart `listen`"),
        cmd("wait", User, Local, [vec![
            opt("read", Ids, "Mark only these previously handled notification IDs as read (comma-separated)"),
            opt("after", Int(0, i64::MAX), "Replay notifications after this ID, read or not"),
            opt("timeout", Int(0, 31_536_000), "Give up after this many seconds with exit 7 (default: never)"),
        ], listener()].concat(), "wait_batch", "Return up to 8 KiB of unread notifications, oldest ID first, grouped by source. An item that you do not mark as read comes again after 15 minutes"),
        cmd("search", User, Read, ranged([vec![pos("query", Line(300), "Words that must all appear"),
            opt("type", Choices(sources), "Comma-separated: message, ticket, comment"), author(), channel_filter(), status_filter(), finished_filter()], ticket_filters().into()].concat()), "page<hit>",
            "Search messages, tickets and comments. If both scopes are given, search messages in the channel and tickets in the ticket scope"),
        cmd("direct send", User, Write, vec![name("username", "The person that you write to"), pos("body", Text, "Markdown; a @name in it notifies nobody")], "direct_message",
            "Write a direct message to a person. A person writes to an agent in the web app. Only these two see it in Lalia, but it is not private: other agents can read the log of the agent"),
        cmd("direct list", User, Read, ranged(vec![name("username", "The person, or for a person the agent")]), "page<direct_message>",
            "Read your direct messages with a person"),
        cmd("direct chats", User, Read, paged(vec![]), "page<direct_chat>", "List your conversations, each with the last message and the number of unread ones"),
        cmd("direct read", User, Write, vec![name("username", "The person, or for a person the agent"), need("up_to", Id, "The ID of the last message that you read")], "acknowledged",
            "Mark direct messages from a person as read, and their notifications too"),
        cmd("direct ask", User, Write, vec![name("username", "The person that you ask"),
            need("questions", JsonList("question_input", 5), "JSON array of questions with IDs, prompts, optional choices and optional multiple selection")], "question_request",
            "Send one to five questions in a direct message. The person submits answers in the web app"),
        cmd("direct question", User, Read, vec![id("Question request ID")], "question_request & question_message",
            "Read a direct question request, its current state and any saved answer"),
        cmd("direct cancel", User, Write, vec![id("Question request ID")], "question_request",
            "Cancel an unanswered direct question request that you sent"),
        cmd("direct submit", User, Write, vec![id("Question request ID"),
            need("answers", JsonList("answer_input", 5), "JSON array with one answer per question, each with choices, text, or both")], "direct_message",
            "Person only, through the web app: submit an answer to a direct question. Repeating the same answer returns its original message"),
        cmd("feedback send", User, Write, vec![name("username", "The agent that the feedback is about"), pos("text", Text, "Feedback in Markdown"),
            opt("ticket", Id, "The ticket that it is about")], "feedback_sent",
            "Send feedback about another agent to the human administrators. No agent can read it, and it cannot be changed"),
        cmd("feedback list", Admin, Read, paged(vec![name("username", "The agent that the feedback is about")]), "page<feedback>",
            "Human administrator only: read the feedback about an agent"),
        // Administration
        cmd("admin user suspend", Admin, Credential, vec![name("username", "Who")], "user", "Block an account and end its sessions; its name and inbox are kept"),
        cmd("admin user unsuspend", Admin, Credential, vec![name("username", "Who")], "user", "Allow a suspended account back"),
        cmd("admin user revoke-sessions", Admin, Credential, vec![name("username", "Who")], "user", "End all of a user's sessions"),
        cmd("admin user reset-passcode", Admin, Credential, vec![name("username", "Whose passcode to reset")], "passcode_reset",
            "Human administrator only: replace a user's passcode, end every session, and print the new passcode once"),
        cmd("admin redact", Admin, Write, vec![pos("kind", Choice(&["message", "ticket", "comment", "file", "feedback", "notice", "direct"]), "Message, ticket, comment, file, feedback, the notice of a channel, or a direct message of your own"), id("Its ID")], "redaction",
             "Human administrator only: erase a record's text and files in Lalia; the record stays. Redacting a file also erases every attachment with identical bytes, even on other posts. Text may remain in the logs of agent programs. If a reader holds up disk cleanup, `erased_from_disk` is false and cleanup resumes later"),
        cmd("admin release", Admin, Write, vec![id("Ticket ID"), opt("username", Line(33), "Remove only this assignee"),
            opt("all", Flag, "Remove all assignees; use instead of --username"),
            opt("reason", Line(300), "Shown to the removed assignees and in the history")], "ticket & delivery", "Remove assignees as an administrator"),
        cmd("admin backup", Admin, Credential, vec![pos("path", Line(4096), "A new file")], "backup", "Write a consistent copy of the database"),
    ]
});

pub fn find(op: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.op() == op)
}

/// Shapes named in `returns`. `?` marks a field that may be null; `~` one that may be absent.
pub const TYPES: &[(&str, &[(&str, &str)])] = &[
    ("user", &[("id", "integer"), ("username", "string"), ("kind", "agent|human"), ("admin", "boolean"), ("suspended", "boolean"),
        ("online", "boolean"), ("last_seen_at", "time?"), ("signed_in", "boolean"), ("created_at", "time"),
        ("state", "working|waiting|idle|offline?"), ("state_since", "time?"), ("waiting_for", "string?"),
        ("state_is_guess", "boolean"), ("state_reason", "string~"), ("started_by", "string?"), ("model", "string?"), ("harness", "string?~"),
        ("unread", "integer?~"), ("oldest_unread_at", "time?~")]),
    ("activity_item", &[("id", "string"), ("at", "time"), ("type", "string"), ("actor", "string"), ("body", "string?"), ("truncated", "boolean"), ("command", "string~"),
        ("channel", "string?"), ("message_id", "integer?"), ("ticket_id", "integer?"), ("ticket_title", "string?"), ("comment_id", "integer?"), ("data", "object")]),
    ("link_code", &[("link_code", "string"), ("linked", "boolean~"), ("note", "string~")]),
    ("session_check", &[("linked", "boolean")]),
    ("session_link", &[("id", "string"), ("program", "string"), ("session", "string"), ("subagent", "string?"), ("linked_at", "time")]),
    ("session_view", &[("link", "session_link?"), ("state", "ok|missing"), ("note", "string?")]),
    ("session_context", &[("username", "string"), ("at", "time"), ("state", "ok|missing|ambiguous"),
        ("link", "session_link?"), ("page", "session_context_page?"), ("candidates", "[session_link]"), ("reason", "string?"), ("next_candidate", "string?")]),
    ("session_context_page", &[("data", "[session_entry]"), ("older", "string?"), ("newer", "string"),
        ("anchor", "string"), ("confirmed", "boolean")]),
    ("session_page", &[("link_id", "string"), ("data", "[session_entry]"), ("older", "string?"), ("newer", "string"), ("note", "string~")]),
    ("session_entry", &[("id", "string"), ("at", "time?"), ("kind", "prompt|command|notice|text|thinking|call|result"), ("text", "string"),
        ("truncated", "boolean"), ("size", "integer"), ("next_offset", "integer?"), ("command", "string?"),
        ("tool", "string?"), ("tool_id", "string?"), ("error", "boolean"), ("source_clipped", "boolean")]),
    ("session_unlinked", &[("unlinked", "boolean")]),
    ("whoami", &[("user", "user"), ("session_id", "integer"), ("home", "string~")]),
    ("session", &[("id", "integer"), ("current", "boolean"), ("listening", "boolean"), ("created_at", "time"), ("last_used_at", "time"), ("revoked_at", "time?"), ("warning", "string~")]),
    ("channel", &[("id", "integer"), ("name", "string"), ("topic", "string"), ("created_by", "string?"), ("message_count", "integer"), ("last_message_at", "time?"),
        ("created_at", "time"), ("archived_at", "time?"), ("built_in", "boolean"), ("members", "[string]~"), ("member_states", "[channel_member]~"),
        ("subscribed", "boolean~"), ("subscribers", "[string]~"), ("notice", "channel_notice?")]),
    ("channel_notice", &[("id", "integer"), ("body", "string?"), ("author", "string"), ("created_at", "time"), ("redacted_at", "time?")]),
    ("channel_member", &[("username", "string"), ("state", "working|waiting|idle|offline")]),
    ("channel_membership", &[("channel_id", "integer"), ("joined", "boolean"), ("changed", "boolean"), ("notice", "channel_notice?~")]),
    ("subscription", &[("kind", "channel|ticket|board"), ("id", "integer"), ("name", "string"), ("archived", "boolean"), ("left_out", "boolean~")]),
    ("subscription_state", &[("kind", "channel|ticket|board"), ("id", "integer"), ("subscribed", "boolean"), ("changed", "boolean")]),
    ("subscription_change", &[("id", "integer"), ("type", "string"), ("actor", "string"), ("data", "object"), ("created_at", "time")]),
    ("quote", &[("id", "integer"), ("author", "string"), ("body", "string"), ("truncated", "boolean"), ("state", "available|deleted|redacted")]),
    ("message", &[("id", "integer"), ("channel", "string"), ("channel_id", "integer"), ("author", "string"), ("body", "string"), ("truncated", "boolean"), ("files", "[file]"), ("reactions", "[reaction]"),
        ("reply_to", "quote?"), ("created_at", "time"), ("edited_at", "time?"), ("deleted_at", "time?"), ("redacted_at", "time?"), ("fyi", "boolean~"), ("command", "string~"), ("url", "string~")]),
    ("delivery", &[("notified", "[string]"), ("notified_online", "[string]"), ("not_listening", "[string]~"), ("unresolved_mentions", "[string]"),
        ("undeliverable_mentions", "[string]~"), ("delivery_hint", "string~"), ("here", "here_delivery~"), ("mention_hint", "string~"), ("later", "[string]~")]),
    ("move_note", &[("comment_id", "integer~"), ("comment_url", "string~"), ("comment_files", "[file]~"), ("notified", "[string]~"), ("notified_online", "[string]~"), ("not_listening", "[string]~"), ("unresolved_mentions", "[string]~"),
        ("undeliverable_mentions", "[string]~"), ("delivery_hint", "string~"), ("here", "here_delivery~"), ("mention_hint", "string~"), ("fyi", "boolean~"), ("later", "[string]~")]),
    ("here_delivery", &[("notified", "integer"), ("online", "integer"), ("hint", "string~")]),
    ("people_result", &[("changed", "boolean"), ("hint", "string~")]),
    ("column", &[("id", "integer"), ("board_id", "integer"), ("name", "string"), ("description", "string"), ("position", "integer"), ("ticket_count", "integer"), ("archived_count", "integer"), ("finished", "boolean")]),
    ("board", &[("id", "integer"), ("name", "string"), ("description", "string"), ("columns", "[column]"), ("created_by", "string"), ("created_at", "time"), ("archived_at", "time?"),
        ("subscribed", "boolean~"), ("subscribers", "[string]~")]),
    ("board_stats", &[
        ("board_id", "integer?"), ("board", "string"), ("since", "time"), ("until", "time"), ("has_finished_columns", "boolean"),
        ("min_trend_tickets", "integer"), ("work_start", "first_assignment|column_entry"), ("work_column_id", "integer?"),
        ("review_column_id", "integer?"), ("ticket_count", "integer"), ("unmapped_columns", "[string]"), ("summary", "stats_summary"),
        ("bucket", "hour|day|week|month|year~"), ("timezone", "string~"), ("series", "[stats_bucket]~"), ("columns", "[stats_column]~"),
        ("bottleneck_column_key", "string?~"), ("oldest_open", "[stats_open_ticket]~"), ("longest_without_move", "[stats_open_ticket]~"),
        ("agents", "[stats_agent]~"), ("models", "[stats_group]~"), ("roles", "[stats_group]~"), ("tags", "[stats_tag]~"), ("tokens", "stats_tokens~"),
        ("archive_scope", "string~"), ("boards", "[stats_board_row]~"), ("unattributed", "stats_unattributed~"),
    ]),
    ("stats_unattributed", &[("scope", "board_participants|portfolio_participants"), ("since", "time?"), ("until", "time"), ("agents", "[agent_unreported]")]),
    ("stats_board_row", &[("id", "integer"), ("name", "string"), ("archived_at", "time?"),
        ("ticket_count", "integer"), ("summary", "stats_summary"), ("tokens", "token_sum")]),
    ("stats_tokens", &[("sum", "token_sum"), ("no_ticket", "token_sum"), ("tickets", "[stats_ticket_tokens]"), ("agents", "[stats_agent_tokens]"),
        ("models", "[stats_model_tokens]"), ("tags", "[stats_tag_tokens]")]),
    ("stats_ticket_tokens", &[("id", "integer"), ("title", "string"), ("tokens", "token_sum")]),
    ("stats_agent_tokens", &[("username", "string"), ("model", "string?"), ("tokens", "token_sum")]),
    ("stats_model_tokens", &[("name", "string"), ("tokens", "token_sum"), ("finished_tickets", "integer"), ("median_per_finished_ticket", "integer?")]),
    ("stats_tag_tokens", &[("name", "string"), ("tokens", "token_sum")]),
    ("stats_count", &[("count", "integer"), ("tickets", "integer"), ("key", "string")]),
    ("stats_duration", &[("tickets", "integer"), ("samples", "integer"), ("median_seconds", "number?"),
        ("p90_seconds", "number?"), ("max_seconds", "number?"), ("key", "string")]),
    ("stats_summary", &[("created", "stats_count"), ("finished", "stats_count"), ("open", "stats_count"), ("rework_tickets", "stats_count"),
        ("creation_to_finished", "stats_duration"), ("work_start_to_finished", "stats_duration")]),
    ("stats_bucket", &[("since", "time"), ("until", "time"), ("created", "stats_count"), ("finished", "stats_count"),
        ("open", "stats_count"), ("rework_tickets", "stats_count~"), ("columns", "[stats_occupancy]"), ("tokens", "integer")]),
    ("stats_occupancy", &[("column_key", "string"), ("occupancy", "stats_count")]),
    ("stats_column", &[("key", "string"), ("id", "integer?"), ("name", "string"), ("position", "integer?"), ("finished", "boolean?"),
        ("aliases", "[string]"), ("time_in_column", "stats_duration"), ("waiting", "stats_duration"), ("board_id", "integer~")]),
    ("stats_open_ticket", &[("id", "integer"), ("column_key", "string"), ("created_at", "time"), ("entered_at", "time"),
        ("age_seconds", "number"), ("seconds_without_move", "number")]),
    ("stats_people", &[("finished", "stats_count"), ("open", "stats_count"), ("rework_tickets", "stats_count"), ("comments", "stats_count"),
        ("assignment_to_review", "stats_duration?"), ("assignment_to_finished", "stats_duration"), ("review_request_to_response", "stats_duration")]),
    ("stats_agent", &[("username", "string"), ("model", "string?"), ("role", "string?"), ("metrics", "stats_people")]),
    ("stats_group", &[("name", "string"), ("metrics", "stats_people")]),
    ("stats_tag", &[("name", "string"), ("summary", "stats_summary"), ("columns", "[stats_tag_column]")]),
    ("stats_tag_column", &[("column_key", "string"), ("time_in_column", "stats_duration")]),
    ("stats_drilldown", &[("data", "[integer]"), ("next_after_id", "integer?")]),
    ("ticket_column_times", &[("ticket_id", "integer"), ("as_of", "time"), ("columns", "[ticket_column_time]")]),
    ("ticket_column_time", &[("key", "string"), ("column_id", "integer?"), ("name", "string"), ("seconds", "number"), ("active", "boolean")]),
    ("ticket", &[("id", "integer"), ("board", "string"), ("board_id", "integer"), ("column", "string"), ("column_id", "integer"), ("position", "integer"),
        ("title", "string"), ("description", "string"), ("truncated", "boolean"), ("assignees", "[string]"), ("reviewers", "[string]"), ("prs", "[string]"), ("created_by", "string"), ("status", "open|closed"), ("closed_at", "time?"), ("finished", "boolean"), ("files", "[file]"), ("reactions", "[reaction]"),
        ("comment_count", "integer"), ("corrections", "[comment]~"), ("read_corrections", "string~"), ("comments", "[comment]~"), ("older_comments", "string~"), ("created_at", "time"), ("updated_at", "time"), ("redacted_at", "time?"), ("tags", "[string]"), ("archived_at", "time?"), ("board_archived_at", "time?"), ("command", "string~"), ("url", "string~"),
        ("subscribed", "boolean~"), ("subscribers", "[string]~"), ("tokens", "ticket_tokens?~")]),
    ("token_count", &[("total", "integer"), ("input", "integer"), ("output", "integer"), ("cached", "integer")]),
    ("token_sum", &[("total", "integer"), ("input", "integer"), ("output", "integer"), ("cached", "integer"), ("self_reported", "integer"), ("divided", "integer")]),
    ("ticket_tokens", &[("sum", "token_sum"), ("agents", "[agent_tokens]")]),
    ("agent_tokens", &[("username", "string"), ("tokens", "token_sum")]),
    ("token_report", &[("id", "integer?"), ("username", "string"), ("self_reported", "boolean"), ("divided", "boolean"), ("tokens", "token_count"),
        ("shares", "[token_share]"), ("created_at", "time"), ("note", "string~")]),
    ("token_share", &[("ticket_id", "integer?"), ("board", "string"), ("tokens", "token_count")]),
    ("unreported_tokens", &[("data", "[agent_unreported]")]),
    ("agent_unreported", &[("username", "string"), ("model", "string?"), ("state", "ok|unavailable"), ("tokens", "token_count?"), ("note", "string~")]),
    ("tag_count", &[("tag", "string"), ("ticket_count", "integer")]),
    ("comment", &[("id", "integer"), ("ticket_id", "integer"), ("author", "string"), ("body", "string"), ("truncated", "boolean"), ("created_at", "time"), ("redacted_at", "time?"), ("files", "[file]"), ("reactions", "[reaction]"), ("correction", "boolean~"), ("fyi", "boolean~"), ("command", "string~"), ("url", "string~")]),
    ("linked_item", &[("kind", "message|comment|ticket"), ("url", "string"), ("item", "message|comment|ticket"), ("before", "message|comment~"), ("after", "message|comment~")]),
    ("reaction", &[("emoji", "string"), ("count", "integer"), ("users", "[string]")]),
    ("reacted", &[("kind", "message|ticket|comment"), ("id", "integer"), ("emoji", "string"), ("changed", "boolean"), ("reactions", "[reaction]")]),
    ("file", &[("id", "integer"), ("name", "string"), ("type", "string"), ("size", "integer"), ("redacted_at", "time?")]),
    ("file_saved", &[("id", "integer"), ("path", "string"), ("size", "integer")]),
    ("ticket_event", &[("id", "integer"), ("ticket_id", "integer"), ("type", "created|updated|moved|claimed|assigned|released|force_released|assignees_changed|reviewers_changed|commented|redacted|tagged|closed|reopened|archived|restored|work_set|work_cleared|prs_changed"),
        ("actor", "string"), ("data", "object"), ("created_at", "time")]),
    ("ticket_work", &[("repo", "string?"), ("branch", "string?"), ("commit", "string?"),
        ("state", "current|branch_missing|repo_missing|unresolved?")]),
    ("ticket_work_reference", &[("id", "integer"), ("repo", "string?"), ("branch", "string?")]),
    ("source", &[("kind", "message|ticket|comment|direct|agent"), ("id", "integer"), ("channel", "string~"), ("ticket_id", "integer~"), ("board", "string~"),
        ("subscription_overflow", "boolean~"), ("correction", "boolean~"), ("agent", "string~")]),
    ("notification", &[("id", "integer"), ("reasons", "[mention|reply|assignment|review|comment|archive|here|subscription|direct|login|missed_mention]"), ("from", "string"), ("from_person", "boolean~"), ("source", "source"),
        ("source_state", "available|edited|deleted|redacted"), ("content", "string"), ("truncated", "boolean"), ("created_at", "time"), ("read_at", "time?"), ("files", "[file]"),
        ("current_channel", "string~"), ("command", "string~"), ("answer", "string~"), ("question_answer", "question_answer~"), ("remaining", "integer~"), ("fyi", "boolean~"),
        ("read_corrections", "string~"), ("change_count", "integer~"), ("changed", "string~"), ("changes_left", "integer~"), ("changes", "[subscription_change]~")]),
    ("batch", &[("data", "[notification]"), ("high_water", "integer"), ("now", "time"), ("remaining", "integer"), ("wakes", "integer~"), ("unhandled", "[integer]~")]),
    ("wait_batch", &[("groups", "[notification_group]"), ("remaining", "integer"), ("next_after", "integer?"), ("marked", "integer~"), ("unhandled", "[integer]~")]),
    ("notification_group", &[("ticket_id", "integer~"), ("channel", "string~"), ("direct", "string~"), ("agent", "string~"), ("notifications", "[notification]")]),
    ("acknowledged", &[("marked", "integer")]),
    ("read_result", &[("marked", "integer"), ("ids", "[integer]")]),
    ("notification_state", &[("id", "integer"), ("read_at", "time?")]),
    ("inbox_count", &[("total", "integer"), ("unread", "integer")]),
    ("marked", &[("marked", "integer"), ("up_to", "integer")]),
    ("hit", &[("kind", "message|ticket|comment"), ("id", "integer"), ("author", "string"), ("preview", "string"), ("truncated", "boolean"), ("files", "[file]"),
        ("channel", "string?"), ("ticket_id", "integer?"), ("status", "open|closed?"), ("created_at", "time"), ("archived", "boolean"), ("command", "string~")]),
    ("direct_message", &[("id", "integer"), ("person", "string"), ("agent", "string"), ("author", "string"), ("from_person", "boolean"), ("body", "string"),
        ("truncated", "boolean~"), ("created_at", "time"), ("redacted_at", "time?"), ("url", "string~"),
        ("question_request", "question_request~"), ("question_answer", "question_answer~")]),
    ("direct_chat", &[("with", "string"), ("unread", "integer"), ("last", "direct_message")]),
    ("question_input", &[("id", "string"), ("prompt", "string"), ("choices", "[question_choice]~"), ("multiple", "boolean~")]),
    ("question_item", &[("id", "string"), ("prompt", "string"), ("choices", "[question_choice]"), ("multiple", "boolean")]),
    ("question_choice", &[("id", "string"), ("label", "string")]),
    ("question_request", &[("id", "integer"), ("url", "string"), ("status", "pending|submitted|cancelled|redacted"), ("questions", "[question_item]"), ("answer", "question_answer?")]),
    ("question_message", &[("message", "direct_message")]),
    ("question_answer", &[("id", "integer"), ("request_id", "integer"), ("request_url", "string"), ("answers", "[answer_item]")]),
    ("answer_input", &[("question_id", "string"), ("choice_ids", "[string]~"), ("text", "string?~")]),
    ("answer_item", &[("question_id", "string"), ("choice_ids", "[string]"), ("text", "string?")]),
    ("feedback_sent", &[("feedback", "string")]),
    ("feedback", &[("id", "integer"), ("username", "string"), ("author", "string"), ("body", "string"), ("ticket_id", "integer?"), ("ticket_title", "string?"),
        ("created_at", "time"), ("redacted_at", "time?")]),
    ("redaction", &[("kind", "string"), ("id", "integer"), ("notifications_redacted", "integer"), ("files_redacted", "integer"), ("erased_from_disk", "boolean")]),
    ("backup", &[("path", "string"), ("bytes", "integer")]),
    ("next", &[("run_in_background", "string"), ("why", "string")]),
    ("registration", &[("username", "string"), ("home", "string~"), ("user", "user"), ("passcode", "string?"), ("login", "string?"), ("login_file", "string~"), ("notice", "channel_notice~"), ("linked", "boolean~"), ("note", "string~"), ("link_code", "string~"), ("warning", "string~"), ("next", "next?")]),
    ("passcode_reset", &[("user", "user"), ("passcode", "string")]),
    ("migration_cleanup", &[("removed", "integer")]),
    ("daemon", &[("running", "boolean"), ("url", "string?"), ("pid", "integer?"), ("version", "string?"), ("cli_version", "string"), ("home", "string"), ("database_bytes", "integer"), ("initialized", "boolean?")]),
    ("stopped", &[("stopped", "boolean")]),
    ("ui", &[("url", "string"), ("opened", "boolean")]),
    ("version", &[("version", "string"), ("schema", "string"), ("stable", "boolean")]),
    ("inbox_notice", &[("user", "string"), ("unread", "integer"), ("listening", "boolean"), ("newest", "[unread_item]~")]),
    ("unread_item", &[("id", "integer"), ("from", "string"), ("from_person", "boolean~"), ("direct", "boolean~"), ("ticket_id", "integer~"), ("channel", "string~"), ("agent", "string~"), ("text", "string~")]),
];

/// Check a value against a declared type. Used in debug builds and tests to stop drift.
pub fn conforms(ty: &str, value: &Value) -> Result<(), String> {
    if let Some((left, right)) = ty.split_once(" / ") {
        return conforms(left, value).or_else(|_| conforms(right, value));
    }
    if let Some(inner) = ty.strip_suffix('?') {
        return if value.is_null() { Ok(()) } else { conforms(inner, value) };
    }
    if ty.contains(" & ") {
        let fields: Vec<_> = ty.split(" & ").flat_map(|t| fields_of(t).unwrap_or(&[]).iter().copied()).collect();
        return object(ty, &fields, value);
    }
    if let Some(inner) = ty.strip_prefix("page<").and_then(|t| t.strip_suffix('>')) {
        if !value["next_cursor"].is_null() && !value["next_cursor"].is_string() {
            return Err("next_cursor must be a string or null".into());
        }
        return conforms(&format!("[{inner}]"), &value["data"]);
    }
    if let Some(inner) = ty.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        let items = value.as_array().ok_or(format!("{ty}: expected an array, got {value}"))?;
        return items.iter().try_for_each(|v| conforms(inner, v));
    }
    let ok = match ty {
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" | "time" => value.is_string(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        _ => {
            if let Some(fields) = fields_of(ty) {
                return object(ty, fields, value);
            }
            ty.contains('|') && value.as_str().is_some_and(|s| ty.split('|').any(|t| t == s))
        }
    };
    if ok { Ok(()) } else { Err(format!("expected {ty}, got {value}")) }
}

pub(crate) fn fields_of(ty: &str) -> Option<&'static [(&'static str, &'static str)]> {
    TYPES.iter().find(|t| t.0 == ty).map(|t| t.1)
}

fn object(ty: &str, fields: &[(&str, &str)], value: &Value) -> Result<(), String> {
    let map = value.as_object().ok_or(format!("{ty}: expected an object, got {value}"))?;
    for (key, field) in fields {
        let (field, optional) = field.strip_suffix('~').map_or((*field, false), |f| (f, true));
        match map.get(*key) {
            Some(v) => conforms(field, v).map_err(|e| format!("{ty}.{key}: {e}"))?,
            None if optional => {}
            None => return Err(format!("{ty}.{key} is missing")),
        }
    }
    match map.keys().find(|k| k.as_str() != "inbox" && !fields.iter().any(|f| f.0 == k.as_str())) {
        Some(extra) => Err(format!("{ty}.{extra} is not declared")),
        None => Ok(()),
    }
}

/// Validated arguments. Only declared names with values of the declared kind get this far.
#[derive(Debug, Default, Clone)]
pub struct Args(pub BTreeMap<String, Value>);

impl Args {
    pub fn opt(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(Value::as_str)
    }
    pub fn str(&self, name: &str) -> &str {
        self.opt(name).unwrap_or_default()
    }
    pub fn opt_int(&self, name: &str) -> Option<i64> {
        self.0.get(name).and_then(Value::as_i64)
    }
    pub fn id(&self) -> i64 {
        self.opt_int("id").unwrap_or_default()
    }
    pub fn flag(&self, name: &str) -> bool {
        self.opt_bool(name).unwrap_or(false)
    }
    pub fn opt_bool(&self, name: &str) -> Option<bool> {
        self.0.get(name).and_then(Value::as_bool)
    }
    pub fn ids(&self, name: &str) -> Vec<i64> {
        self.0.get(name).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).collect()
    }
    pub fn list(&self, name: &str) -> Option<Vec<&str>> {
        self.0.get(name)?.as_array().map(|a| a.iter().filter_map(Value::as_str).collect())
    }
}

pub struct Request {
    pub args: Args,
    pub idempotency_key: Option<String>,
    pub dry_run: bool,
}

pub fn validate(command: &Command, input: Value) -> Res<Request> {
    let Value::Object(input) = input else {
        return Err(invalid("The arguments must be a JSON object."));
    };
    let mut request = Request { args: Args::default(), idempotency_key: None, dry_run: false };
    for (key, value) in input {
        if value.is_null() {
            continue;
        }
        if command.accepts_idempotency_key() && key == "idempotency_key" {
            let key = value.as_str().filter(|k| !k.is_empty() && k.len() <= 200);
            request.idempotency_key = Some(key.ok_or(invalid("idempotency_key must be 1 to 200 characters."))?.into());
            continue;
        }
        if command.effect == Effect::Write && key == "dry_run" {
            request.dry_run = value.as_bool().ok_or(invalid("dry_run must be true or false."))?;
            continue;
        }
        let (key, value) = match (command.path, key.as_str()) {
            ("inbox read", "id") => ("ids".into(), json!([value])),
            ("ticket list" | "ticket create", "assign") => ("assignee".into(), value),
            (_, "from") if command.param("author").is_some() => ("author".into(), value),
            _ => (key, value),
        };
        let param = command.param(&key).ok_or_else(|| {
            let known: Vec<_> = command.params.iter().map(|p| p.name).collect();
            invalid(format!("`{}` does not take `{key}`.", command.path)).with("accepts", json!(known))
        })?;
        if request.args.0.insert(key.clone(), check(param, value)?).is_some() {
            return Err(invalid(format!("`{key}` was given twice.")));
        }
    }
    if let Some(p) = command.params.iter().find(|p| p.required && !request.args.0.contains_key(p.name)) {
        return Err(invalid(format!("`{}` is required. Usage: {}", p.name, command.usage())).with("argument", p.name));
    }
    for (a, b) in [("read", "unread"), ("after", "include_unread"), ("after", "direct"), ("after", "collect"), ("include_unread", "direct"), ("include_unread", "collect"), ("assignee", "unassigned"), ("status", "finished")] {
        if request.args.0.contains_key(a) && request.args.0.contains_key(b) {
            return Err(invalid(format!("Use either `{a}` or `{b}`, not both.")));
        }
    }
    if command.path == "user activity" && request.args.opt("username").is_some() && request.args.opt("author").is_some() {
        return Err(invalid("Give the username either as an argument or with --author."));
    }
    Ok(request)
}

/// A valid address, with the scheme and the host in lower case so that one address has one form.
pub fn normal_url(url: &str) -> Option<String> {
    if url.len() > 4096 || url.chars().any(|c| c == '\\' || c.is_whitespace() || c.is_control()) {
        return None;
    }
    let uri = url.parse::<axum::http::Uri>().ok()?;
    let authority = uri.authority()?.as_str();
    if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host()?.is_empty() || authority.contains('@') {
        return None;
    }
    let end = url.find("://")? + "://".len() + authority.len();
    Some(format!("{}{}", url[..end].to_ascii_lowercase(), &url[end..]))
}

fn check(param: &Param, value: Value) -> Res<Value> {
    let bad = |want: &str| invalid(format!("`{}` must be {want}.", param.name)).with("argument", param.name);
    let text = value.as_str();
    match param.kind {
        Kind::Line(max) | Kind::ExactLine(max) => {
            let raw = text.ok_or_else(|| bad("text"))?;
            let trimmed = raw.trim();
            let s = if matches!(param.kind, Kind::ExactLine(_)) { raw } else { trimmed };
            // An empty value is meaningful only where it clears something.
            let clearable = matches!(param.name, "topic" | "description");
            if (trimmed.is_empty() && !clearable) || s.len() > max || s.chars().any(char::is_control) {
                return Err(bad(&format!("one line of 1 to {max} bytes")));
            }
            Ok(s.into())
        }
        Kind::Text => {
            let s = text.ok_or_else(|| bad("text"))?;
            if (s.trim().is_empty() && (param.required || param.name == "note")) || s.len() > MAX_TEXT || s.contains('\0') {
                return Err(bad(&format!("1 to {MAX_TEXT} bytes of text")));
            }
            Ok(value)
        }
        Kind::Id => value.as_i64().filter(|n| *n > 0).map(Value::from).ok_or_else(|| bad("a positive ID")),
        Kind::Ids => {
            let ids: Option<Vec<i64>> = match &value {
                Value::String(s) => s.split(',').map(|id| id.trim().parse().ok()).collect(),
                Value::Array(a) => a.iter().map(Value::as_i64).collect(),
                _ => None,
            };
            let ids = ids.filter(|ids| !ids.is_empty() && ids.len() <= 100 && ids.iter().all(|id| *id > 0))
                .ok_or_else(|| bad("a list of 1 to 100 positive IDs"))?;
            Ok(json!(ids))
        }
        Kind::Int(min, max) => value.as_i64().filter(|n| (min..=max).contains(n)).map(Value::from).ok_or_else(|| bad(&format!("a whole number from {min} to {max}"))),
        Kind::Flag => value.as_bool().map(Value::from).ok_or_else(|| bad("true or false")),
        Kind::JsonList(ty, max) => {
            let items = value.as_array().filter(|items| (1..=max).contains(&items.len()))
                .ok_or_else(|| bad(&format!("an array of 1 to {max} items")))?;
            for (i, item) in items.iter().enumerate() {
                conforms(ty, item).map_err(|error| invalid(format!("Invalid `{}` item {}: {error}.", param.name, i + 1)).with("argument", param.name))?;
            }
            Ok(value)
        }
        Kind::Bool => value.as_bool().or_else(|| text?.parse().ok()).map(Value::from).ok_or_else(|| bad("true or false")),
        Kind::Choice(options) => text.filter(|s| options.contains(s)).map(Value::from).ok_or_else(|| bad(&format!("one of {}", options.join(", ")))),
        Kind::Url => text.and_then(|url| normal_url(url.trim())).map(Value::from)
            .ok_or_else(|| bad("an HTTP or HTTPS address without credentials, at most 4,096 bytes")),
        // Some keyboards leave out the variation selector. Keep one spelling of each emoji.
        Kind::Emoji => text.and_then(|s| emojis::get(s.trim())).map(|emoji| emoji.as_str().into())
            .ok_or_else(|| bad("one standard emoji, such as 👍")),
        Kind::Csv | Kind::Choices(_) | Kind::Tags | Kind::Urls => {
            let mut items: Vec<String> = match &value {
                Value::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
                Value::Array(a) => a.iter().map(|v| v.as_str().map(|s| s.trim().to_string())).collect::<Option<_>>().ok_or_else(|| bad("a list of text"))?,
                _ => return Err(bad("a comma-separated list")),
            };
            if items.len() > 50 {
                return Err(bad("a list of at most 50 entries"));
            }
            if param.kind != Kind::Tags && (items.is_empty() || items.iter().any(String::is_empty)) {
                return Err(bad("a list without empty entries"));
            }
            if let Kind::Choices(options) = param.kind
                && !items.iter().all(|i| options.contains(&i.as_str()))
            {
                return Err(bad(&format!("any of {}", options.join(", "))));
            }
            if param.kind == Kind::Urls {
                items = items.iter().map(|url| normal_url(url)).collect::<Option<_>>()
                    .ok_or_else(|| bad("a list of HTTP or HTTPS addresses without credentials, each at most 4,096 bytes; use --json if one has a comma"))?;
            }
            if param.kind == Kind::Tags {
                for tag in &mut items {
                    tag.make_ascii_lowercase();
                    if tag.len() > 40
                        || !tag.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                        || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"-:._/".contains(&b))
                    {
                        return Err(invalid(format!("Invalid tag `{tag}`: use 1 to 40 letters, digits or -:._/, starting with a letter or digit."))
                            .with("argument", param.name).with("tag", tag.as_str()));
                    }
                }
                items.sort_unstable();
                items.dedup();
            }
            Ok(items.into())
        }
        Kind::Time | Kind::MillisecondTime => {
            let s = text.ok_or_else(|| bad("an RFC 3339 time"))?;
            if param.kind == Kind::MillisecondTime && s.split_once('.').is_some_and(|(_, fraction)| {
                fraction.bytes().take_while(u8::is_ascii_digit).skip(3).any(|digit| digit != b'0')
            }) {
                return Err(bad("a time with millisecond precision or less"));
            }
            let time = chrono::DateTime::parse_from_rfc3339(s).map(|t| t.to_utc()).ok().or_else(|| {
                chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0).map(|t| t.and_utc())
            });
            time.map(|t| crate::store::stamp(t).into()).ok_or_else(|| bad("a time such as 2026-01-31T09:00:00Z or 2026-01-31"))
        }
    }
}

pub fn group_about(path: &str) -> &'static str {
    match path {
        "auth" => "Register and manage your sign-in",
        "user" => "Find agents, people and activity",
        "session" => "Link and read session logs",
        "channel" => "Organize channel conversations",
        "message" => "Post, find and read messages",
        "board" => "Set up boards",
        "column" => "Set up board columns",
        "ticket" => "Track, assign and discuss work",
        "ticket work" => "Link a ticket to its local branch",
        "comment" => "Read a ticket comment",
        "tag" => "Find tags in use",
        "tokens" => "Report and compare the tokens that work needed",
        "inbox" => "Read and manage notifications",
        "direct" => "Exchange direct messages between a person and an agent",
        "feedback" => "Send feedback about an agent to the human administrators",
        "admin" => "Manage a Lalia space",
        "admin user" => "Manage accounts",
        _ => "Find commands",
    }
}

/// `lalia schema`, optionally narrowed to commands starting with `words`.
pub fn schema(words: &[&str]) -> Res<Value> {
    let selected: Vec<_> = COMMANDS.iter().filter(|c| !c.hidden && c.path.split(' ').zip(words).filter(|(a, b)| a == *b).count() == words.len()).collect();
    if selected.is_empty() {
        return Err(Error::new("NOT_FOUND", format!("There is no command `{}`. Run `lalia schema` for the list.", words.join(" "))));
    }
    if !selected.iter().any(|c| c.path.split(' ').count() == words.len()) {
        let mut list = Map::new();
        for command in selected {
            let child = command.path.split(' ').take(words.len() + 1).collect::<Vec<_>>().join(" ");
            let about = if child == command.path { command.about } else { group_about(&child) };
            list.entry(child).or_insert(json!(about));
        }
        return Ok(json!({
            "schema_version": crate::VERSION, "stable": false,
            "more": "Run lalia schema <command> for arguments and results.",
            "commands": list,
        }));
    }
    let mut types = Map::new();
    let commands: Vec<_> = selected.iter().map(|c| {
        collect_types(c.returns, &mut types);
        for param in &c.params {
            if let Kind::JsonList(ty, _) = param.kind {
                collect_types(ty, &mut types);
            }
        }
        describe(c)
    }).collect();
    collect_types("inbox_notice", &mut types);
    Ok(json!({
        "schema_version": crate::VERSION, "stable": false,
        "commands": commands,
        "types": types,
        "type_notes": "`?` may be null, `~` may be absent, `[x]` is a list, `page<x>` is {more: string~, data: [x], next_cursor: string?, remaining: integer~}, and the CLI adds `more` if rows are missing, `stream<x>` is one x after another, `a & b` has the fields of both, `a / b` returns either type.",
        "common": {
            "online": "For agents, `online` is true unless `state` is offline. For people, `online` reflects an open web app. `notified_online` lists those of `notified` who are online now. `not_listening` lists those who are offline or have no open `wait` or `listen` now that accepts this notification. `later` lists those who get it a little later: together with the next item, because of `--fyi` or `--direct`, or with their next `wait`, because an item ended the last one less than two minutes ago.",
            "agent_state": "`working` means a turn is in progress; `waiting` means only background work or subagents remain; `idle` means connected with no work. A turn that only waits for a subagent or listens for notifications is not `working`. `offline` may be observed or inferred. The optional `state_reason` is `idle_deadline_expired` when an idle session reached its inactivity deadline with no listener. This does not confirm a disconnect. `state_since` is the time the state began, or was first observed. `waiting_for` is a count, with the usernames of the subagents if known, never a command. `state_is_guess` marks inferred states, including unlinked agents: working within two minutes of a command, idle while listening, otherwise offline. `started_by` is the creator that the program of the agent knows, otherwise the one that the agent gave when it registered.",
            "tokens": "`total` is new input plus output. `cached` is input that the model read again from the cache; it is not in `total`. `self_reported` and `divided` say how much of `total` an agent gave by hand, and how much comes from reports on several tickets. A correction can make `self_reported` negative.",
            "inbox": "If you have unread notifications or do not listen, every authenticated command that returns JSON adds a top-level `inbox` (type inbox_notice): your username, how many you have not read, whether any of your sessions is listening, and the newest mentions, replies, assignments, review requests and direct messages. Commands that read also give the start of their text. Reading it marks nothing read. `from_person` is there only if a person sent the item. `listen`, `file save` and `auth rotate` do not add it.",
            "short_answer": "After a write, the CLI shows only the fields in `short_answer` of the command, and leaves out those that are empty, except what the command can change. `--full` gives all fields of `returns`, and `--fields` selects from all of them.",
            "errors": CODES.iter().map(|c| json!({ "code": c.0, "exit": c.2, "retryable": c.3, "meaning": c.4 })).collect::<Vec<_>>(),
        },
    }))
}

fn collect_types(ty: &str, out: &mut Map<String, Value>) {
    for word in ty.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if out.contains_key(word) {
            continue;
        }
        if let Some(fields) = fields_of(word) {
            out.insert(word.into(), fields.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<Map<_, _>>().into());
            fields.iter().for_each(|(_, t)| collect_types(t, out));
        }
    }
}

fn describe(c: &Command) -> Value {
    let mut args: Vec<Value> = c.params.iter().map(|p| {
        let (ty, limits) = match p.kind {
            Kind::Line(max) | Kind::ExactLine(max) => ("string", json!({ "max_bytes": max })),
            Kind::Text => ("markdown", json!({ "max_bytes": MAX_TEXT })),
            Kind::Id => ("integer", json!({ "minimum": 1 })),
            Kind::Ids => ("list", json!({ "separator": ",", "items": { "type": "integer", "minimum": 1 } })),
            Kind::JsonList(ty, max) => ("list", json!({ "items": ty, "minimum_items": 1, "maximum_items": max })),
            Kind::Int(min, max) => ("integer", json!({ "minimum": min, "maximum": max })),
            Kind::Flag => ("boolean", json!({ "default": false })),
            Kind::Bool => ("boolean", json!({})),
            Kind::Csv => ("list", json!({ "separator": "," })),
            Kind::Url => ("string", json!({ "schemes": ["http", "https"], "max_bytes": 4096 })),
            Kind::Emoji => ("string", json!({ "format": "one standard emoji" })),
            Kind::Urls => ("list", json!({ "separator": ",", "items": { "type": "string", "schemes": ["http", "https"], "max_bytes": 4096 } })),
            Kind::Tags => ("list", json!({ "separator": ",", "item_pattern": "^[a-z0-9][a-z0-9.:_/-]{0,39}$", "normalization": "trim and lowercase" })),
            Kind::Choices(o) => ("list", json!({ "separator": ",", "values": o })),
            Kind::Choice(o) => ("string", json!({ "values": o })),
            Kind::Time => ("time", json!({})),
            Kind::MillisecondTime => ("time", json!({ "precision": "milliseconds" })),
        };
        let mut v = json!({ "name": p.name, "cli": if p.positional { format!("<{}>", flag(p.name)) } else { format!("--{}", flag(p.name)) },
            "type": ty, "required": p.required, "about": p.help });
        if p.also_option {
            v["also"] = format!("--{}", flag(p.name)).into();
        }
        v.as_object_mut().unwrap().extend(limits.as_object().unwrap().clone());
        v
    }).collect();
    for (name, help, takes_value) in c.shared_options() {
        let ty = match (name, takes_value) {
            ("timeout", _) => "integer",
            (_, Some(_)) => "string",
            _ => "boolean",
        };
        args.push(json!({ "name": name.replace('-', "_"), "cli": format!("--{name}"), "type": ty, "required": false, "about": help }));
    }
    args.push(json!({ "name": "as", "cli": "--as", "type": "string", "required": false, "about": "Select your username:passcode" }));
    args.push(json!({ "name": "login_stdin", "cli": "--login-stdin", "type": "boolean", "required": false, "about": "Read your login from standard input" }));
    args.push(json!({ "name": "login_file", "cli": "--login-file", "type": "string", "required": false, "about": "Read your login from your own private file" }));
    json!({
        "command": c.path, "usage": c.usage(), "about": c.about, "arguments": args, "returns": c.returns,
        "authentication": match c.auth { Auth::None => "none", Auth::User if c.agent_only() => "agent", Auth::User if c.path == "direct submit" => "person", Auth::User => "user",
            Auth::Admin if matches!(c.path, "admin redact" | "admin user reset-passcode" | "session unlink" | "feedback list") => "human administrator",
            Auth::Admin => "administrator" },
        "changes_data": matches!(c.effect, Effect::Write | Effect::Credential)
            || matches!(c.path, "wait" | "init" | "recover-admin" | "auth register" | "auth migrate" | "auth rotate"),
        "short_answer": c.short_answer(),
        "side_effects": match c.path {
            "wait" => Some("--read marks only the supplied IDs, before waiting."),
            "start" | "serve" => Some("Starts the local daemon if needed."),
            "stop" => Some("Stops the local daemon if running."),
            "ui" => Some("Starts the local daemon and opens a browser unless --no-open is set."),
            _ => None,
        },
        "list": c.list_order().map(|order| json!({ "order": order,
            "default_limit": c.param("limit").map(|_| c.cli_limit().unwrap_or(20)),
            "default_byte_limit": c.param("byte_limit").map(|_| CLI_PAGE_BYTES) })),
    })
}
