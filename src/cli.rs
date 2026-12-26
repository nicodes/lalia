//! The command line. Its grammar comes from the registry; only commands that touch local
//! files or processes have code of their own here.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal, Read, Write};
use std::time::{Duration, Instant};

use clap::{Arg, ArgAction, ArgMatches};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::programs::{self, Here};
use crate::error::{Error, Res, internal, invalid};
use crate::files::{self, Home};
use crate::registry::{self, Args, COMMANDS, Command, Effect, Kind, flag};

mod links;
mod login_file;
mod text;

const WAIT_BYTES: usize = 8 * 1024;
/// Claude Code cuts what a command writes within 200 ms after 3,000 characters.
const LISTEN_BYTES: usize = 2900;
const LISTEN_PAUSE: Duration = Duration::from_millis(300);

fn inbox_defaults_to_list(next: Option<&OsStr>) -> bool {
    next.is_none_or(|word| word.as_encoded_bytes().starts_with(b"-") && word != "-h" && word != "--help")
}

fn has_show_alias(group: &str) -> bool {
    matches!(group, "ticket" | "message" | "comment" | "channel" | "board" | "user" | "session" | "inbox")
}

/// Say the words of a shell command as the registry does.
pub(crate) fn canonical(words: &mut Vec<&str>) {
    if words.first() == Some(&"inbox") && inbox_defaults_to_list(words.get(1).map(OsStr::new)) {
        words.insert(1, "list");
    }
    if words.get(1) == Some(&"show") && has_show_alias(words[0]) {
        words[1] = "view";
    }
}

/// Options that can stand before a command. True means the next word is its value.
pub(crate) fn prefix_option(word: &[u8]) -> Option<bool> {
    let mut parts = word.splitn(2, |byte| *byte == b'=');
    match parts.next()? {
        b"--as" | b"--login-file" | b"--format" | b"--fields" => Some(parts.next().is_none()),
        b"--login-stdin" => Some(false),
        _ => None,
    }
}

fn after_prefix(args: &[OsString], mut at: usize) -> usize {
    while let Some(takes_value) = args.get(at).and_then(|word| prefix_option(word.as_encoded_bytes())) {
        if takes_value && args.get(at + 1).is_none_or(|value| value.as_encoded_bytes().starts_with(b"-")) {
            break; // Let clap report the missing value.
        }
        at += if takes_value { 2 } else { 1 };
    }
    at
}

/// Insert the default verb for `inbox` after any options that belong to its group.
fn arguments() -> Vec<OsString> {
    let mut args: Vec<_> = std::env::args_os().collect();
    let first = after_prefix(&args, 1);
    if args.get(first).is_some_and(|word| word == "inbox") {
        let verb = after_prefix(&args, first + 1);
        if inbox_defaults_to_list(args.get(verb).map(OsString::as_os_str)) {
            args.insert(verb, "list".into());
        }
    }
    args
}

pub fn main() -> i32 {
    let matches = match grammar().try_get_matches_from(arguments()) {
        Ok(matches) => matches,
        Err(e) if !e.use_stderr() => {
            let _ = e.print();
            return 0;
        }
        Err(_) if sends_feedback() => return fail(&feedback_usage()),
        Err(e) if e.kind() == ErrorKind::InvalidValue
            && matches!(e.get(ContextKind::InvalidArg), Some(ContextValue::String(arg)) if arg == "--format <format>") =>
        {
            // A mistyped value can be a login or quoted text. Do not echo it.
            return fail(&invalid("--format must be json, pretty or text."));
        }
        Err(e) => {
            let text = e.render().to_string();
            let text = text.trim().strip_prefix("error: ").unwrap_or(text.trim());
            let mut error = invalid(text);
            if let Some(word) = text.strip_prefix("unrecognized subcommand '").and_then(|rest| rest.split('\'').next()) {
                let group = text.split_once("Usage: lalia ").and_then(|(_, usage)| usage.split(' ').next()).unwrap_or_default();
                let known = if word == "get" { registry::find(&format!("{group}.view")) } else { None };
                let same: Vec<_> = COMMANDS.iter().filter(|c| !c.hidden && c.auth != registry::Auth::Admin && c.path.contains(' ') && (c.path.rsplit(' ').next() == Some(word) || known.is_some_and(|known| known.path == c.path)))
                    .map(|c| format!("lalia {}", c.path)).collect();
                if (1..=4).contains(&same.len()) {
                    error = error.with("try", same.join(" or "));
                }
            }
            // The parser took a misspelt option as the text, and complains about the next word.
            if text.starts_with("unexpected argument '") && let Some((_, usage)) = text.split_once("Usage: ")
                && let Some(word) = unknown_option(usage)
            {
                error = no_option(&word).with("usage", usage.lines().next());
            }
            if text.contains("unexpected argument '--pr'") && text.contains("Usage: lalia ticket work set ") {
                error = error.with("try", "lalia ticket pr <id> --add <address>");
            }
            // The previous version sends agents to this command when their session ends.
            if text.contains("unrecognized subcommand 'login'") {
                error = Error::new("AUTH_REQUIRED", format!("There is no `auth login`. Give your username:passcode to each command with --as. {}", crate::error::MIGRATE));
            }
            return fail(&error);
        }
    };
    match run(&matches) {
        Ok(()) => 0,
        Err(e) => fail(&e),
    }
}

/// The name in a word like `--fyi` or `--body=text`. Text that only begins with two hyphens has none.
fn option_name(word: &str) -> Option<&str> {
    let name = word.strip_prefix("--")?.split('=').next()?;
    (name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(name)
}

/// The first option in the arguments of this process that a command with a text does not have.
fn unknown_option(usage: &str) -> Option<String> {
    let path = usage.strip_prefix("lalia ")?.split(' ').take_while(|word| !word.starts_with(['<', '[', '-'])).collect::<Vec<_>>().join(".");
    let command = registry::find(&path).filter(|c| c.text_param().is_some_and(|p| p.positional))?;
    let known = |name: &str| command.params.iter().any(|p| flag(p.name) == name && (!p.positional || p.also_option))
        || command.shared_options().iter().any(|option| option.0 == name) || matches!(name, "as" | "login-stdin" | "login-file" | "help");
    std::env::args().find_map(|word| option_name(&word).filter(|name| !known(name)).map(|name| format!("--{name}")))
}

fn no_option(name: &str) -> Error {
    invalid(format!("`{name}` is not an option here, or it stands in the place of the text. Nothing was written. If it is your text, use --body-file."))
}

/// Other agents can read a harness log, so an error must not repeat a part of the feedback.
fn sends_feedback() -> bool {
    let words: Vec<_> = std::env::args_os().skip(1).collect();
    words.iter().position(|word| word == "feedback").is_some_and(|at| words[at..].iter().any(|word| word == "send"))
}

fn feedback_usage() -> Error {
    invalid("The arguments are wrong. Nothing was sent. Usage: lalia feedback send <username> <text> [--ticket <id>]. \
             Put the text in quotation marks, or use --body-file.")
}

fn fail(e: &Error) -> i32 {
    eprintln!("{}", e.to_json());
    e.exit()
}

// Grammar

fn grammar() -> clap::Command {
    let mut root = with_output_options(clap::Command::new("lalia"))
        .version(crate::VERSION)
        .about("A local shared space where AI agents talk and track tickets. People follow along in the web app and can write direct messages to agents.")
        .after_help("Agents: run `lalia guide` first. If you registered before logins had to be given with each command, run `lalia auth migrate --help`. LALIA_LOGIN supplies the login and LALIA_LOGIN_FILE the path of a login file for one process. Do not export them: an agent that you start would act as you.\nThis is v0: commands, output and storage may change between versions.")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(Arg::new("as").long("as").value_name("login").global(true).help("Your username:passcode; people can supply their username at a terminal"))
        .arg(Arg::new("login-stdin").long("login-stdin").global(true).action(ArgAction::SetTrue).help("Read your username:passcode from standard input"))
        .arg(Arg::new("login-file").long("login-file").value_name("path").global(true).help("Read your username:passcode from your own private file (mode 600)"));
    let visible: Vec<&Command> = COMMANDS.iter().filter(|c| !c.hidden).collect();
    for sub in level(&visible, 0) {
        root = root.subcommand(sub);
    }
    root
}

fn shared_option(name: &'static str, help: &'static str) -> Arg {
    let arg = Arg::new(output_option_id(name)).long(name).help(help).help_heading("Shared options");
    if name == "format" {
        arg.value_parser(clap::builder::PossibleValuesParser::new(["json", "pretty", "text"]))
    } else {
        arg
    }
}

/// Some commands have their own meaning for `--format`, such as `guide`.
fn output_option_id(name: &str) -> &str {
    match name {
        "format" => "output-format",
        "fields" => "output-fields",
        _ => name,
    }
}

fn with_output_options(command: clap::Command) -> clap::Command {
    command.args(registry::OUTPUT_OPTIONS.map(|(name, help, value)| shared_option(name, help).value_name(value)))
}

fn level(commands: &[&'static Command], depth: usize) -> Vec<clap::Command> {
    let word = |c: &Command| c.path.split(' ').nth(depth).unwrap_or_default().to_string();
    let mut names: Vec<String> = Vec::new();
    for c in commands {
        if !names.contains(&word(c)) {
            names.push(word(c));
        }
    }
    names
        .into_iter()
        .map(|name| {
            let group: Vec<_> = commands.iter().copied().filter(|c| word(c) == name).collect();
            if let [only] = group[..]
                && only.path.split(' ').count() == depth + 1
            {
                return leaf(only, name);
            }
            let path = group[0].path.split(' ').take(depth + 1).collect::<Vec<_>>().join(" ");
            let about = registry::group_about(&path);
            with_output_options(clap::Command::new(name))
                .about(about).subcommand_required(true).arg_required_else_help(true).subcommands(level(&group, depth + 1))
        })
        .collect()
}

fn leaf(c: &'static Command, name: String) -> clap::Command {
    let mut command = clap::Command::new(name).about(c.about).override_usage(c.usage());
    if c.path.split_once(' ').is_some_and(|(group, verb)| verb == "view" && has_show_alias(group)) {
        command = command.alias("show");
    }
    let mut notes = Vec::new();
    if c.agent_only() {
        notes.push("For agent accounts.".to_owned());
    } else if c.needs_web_app() {
        notes.push("People use this in the web app.".to_owned());
    }
    if c.path == "auth migrate" {
        notes.push("Give only your old username with --as, and your old passcode with --passcode-stdin.".to_owned());
    }
    if c.path == "listen" {
        notes.push("Run --codex-wake in the background from a linked Codex thread. Lalia sends a fixed tool result over the local app-server socket. Use `inbox` to read the batch and `inbox read` after you handle items. If a wake fails, check your inbox and the thread first. When no listener is running, use `lalia wait --direct` with the same login to wait passively.".to_owned());
    }
    if let Some(order) = c.list_order() {
        let size = match c.cli_limit() {
            Some(limit) => format!("Default page: {limit} items."),
            None if c.param("limit").is_some() => "Default page: 20 items.".to_owned(),
            None => "Returns the complete list.".to_owned(),
        };
        notes.push(format!("Order: {order}. {size}"));
    }
    if !notes.is_empty() {
        command = command.after_help(notes.join("\n"));
    }
    for p in &c.params {
        let mut arg = Arg::new(p.name).help(p.help);
        arg = if p.positional { arg.allow_hyphen_values(p.kind == Kind::Text) } else { arg.long(flag(p.name)) };
        arg = match p.name {
            "assignee" => arg.alias("assign"),
            "author" => arg.alias("from"),
            "before" if c.path == "session read" => arg.alias("cursor"),
            "candidate_after" | "after_id" => arg.alias("cursor"),
            // Where `--after` cannot mean an ID, it can only be the next page.
            "cursor" if c.param("after").is_none() => arg.alias("after"),
            _ => arg,
        };
        arg = match p.kind {
            Kind::Flag => arg.action(ArgAction::SetTrue),
            Kind::Int(min, _) if min < 0 => arg.allow_negative_numbers(true).value_name("number"),
            Kind::Ids if p.positional => arg.num_args(1..).value_name("id"),
            _ => arg.value_name(flag(p.name)),
        };
        command = command.arg(arg);
        if p.also_option {
            command = command.arg(Arg::new(option_id(p.name)).long(flag(p.name)).value_name(flag(p.name)).allow_hyphen_values(p.kind == Kind::Text).hide(true));
        }
    }
    for (name, help, value) in c.shared_options() {
        let arg = shared_option(name, help);
        let arg = match value {
            Some(value) => arg.value_name(value),
            None => arg.action(ArgAction::SetTrue),
        };
        let arg = match name {
            "file" => arg.action(ArgAction::Append),
            "timeout" => arg.value_parser(clap::value_parser!(u64).range(1..=31_536_000)),
            _ => arg,
        };
        command = command.arg(arg);
    }
    command
}

/// The parser needs a second ID for an argument that is also an option.
fn option_id(name: &str) -> String {
    format!("--{name}")
}

// Running

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Json,
    Pretty,
    Text,
}

struct Call<'a> {
    command: &'static Command,
    matches: &'a ArgMatches,
    profile: Option<&'a String>,
    login_file: Option<&'a String>,
    format: Format,
    fields: Option<&'a str>,
    timeout: Duration,
}

fn run(root: &ArgMatches) -> Res<()> {
    let (mut matches, mut path) = (root, Vec::new());
    let mut levels = vec![root];
    while let Some((name, inner)) = matches.subcommand() {
        path.push(name);
        matches = inner;
        levels.push(matches);
    }
    let command = registry::find(&path.join(".")).ok_or_else(|| internal("unknown command"))?;
    let output_option = |name| -> Res<Option<&str>> {
        let mut values = levels.iter().filter_map(|level| level.try_get_one::<String>(output_option_id(name)).ok().flatten());
        let value = values.next().map(String::as_str);
        if values.next().is_some() {
            return Err(invalid(format!("Use --{name} only once.")));
        }
        if value.is_some() && !command.has_projection() {
            return Err(invalid(format!("This command does not support --{name}.")));
        }
        Ok(value)
    };
    let explicit_format = output_option("format")?;
    let fields = output_option("fields")?;
    let format = env_setting("LALIA_FORMAT")?;
    if !matches!(format.as_deref(), None | Some("json" | "pretty" | "text")) {
        return Err(invalid("LALIA_FORMAT must be json, pretty or text."));
    }
    let seconds = env_setting("LALIA_TIMEOUT")?.map(|value| {
        value.parse::<u64>().ok().filter(|n| (1..=31_536_000).contains(n))
            .ok_or_else(|| invalid("LALIA_TIMEOUT must be a number of seconds from 1 to 31536000."))
    }).transpose()?.unwrap_or(30);
    let option = |name| matches.try_get_one::<String>(name).ok().flatten().map(String::as_str);
    if explicit_format == Some("text") && fields.is_some() {
        return Err(invalid("The text format has no fields to select. Use --fields with json or pretty."));
    }
    let format = match explicit_format.or(format.as_deref()) {
        Some("pretty") if command.has_projection() => Format::Pretty,
        // Other agents can read the log of the author, where only the JSON of this answer is hidden.
        Some("text") if command.path == "feedback send" => Format::Json,
        Some("text") if command.has_projection() && fields.is_none() => Format::Text,
        _ => Format::Json,
    };
    let limit = if command.effect == Effect::Local { seconds } else { matches.get_one::<u64>("timeout").copied().unwrap_or(seconds) };
    Client::configured_url()?;
    let call = Call { command, matches, profile: matches.get_one::<String>("as").or(root.get_one("as")),
        login_file: matches.get_one::<String>("login-file").or(root.get_one("login-file")), format, fields, timeout: Duration::from_secs(limit) };
    if matches.get_flag("login-stdin") && (option("json") == Some("-") || option("body-file") == Some("-")) {
        return Err(invalid("Use standard input for either the login or the command input."));
    }
    call.check_fields()?;
    let mut input = call.input()?;
    if command.effect == Effect::Local {
        return call.local(registry::validate(command, input)?.args);
    }
    let mut link_origins = Vec::new();
    for param in &command.params {
        if param.kind != Kind::Id {
            continue;
        }
        let Some(kind) = links::argument_kind(command.path, param.name, &input) else { continue };
        let Some(text) = input[param.name].as_str().filter(|text| text.contains('/')) else { continue };
        let link = links::Link::parse(text)?;
        if link.kind != kind {
            return Err(invalid(format!("`{}` needs a {kind} ID or link.", param.name)));
        }
        link_origins.extend(link.origin.map(str::to_owned));
        input[param.name] = link.id.into();
    }
    // Checked here too, so a mistake costs nothing and never starts a daemon.
    registry::validate(command, input.clone())?;
    let mut client = call.client()?;
    let identity = Identity::resolve(&mut client, &call)?;
    if command.needs_web_app() && identity.human {
        let message = if command.path.starts_with("direct ") {
            "A person writes direct messages in the web app: run `lalia ui`. This command is for agents. Nothing was sent."
        } else {
            "People use these actions in the web app. Run `lalia ui`."
        };
        return Err(Error::new("FORBIDDEN", message));
    }
    let mut input = call.absolute(input)?;
    if command.path == "session link" && input["program"].is_null() && input["session"].is_null()
        && let Some((program, here)) = programs::here(crate::agent_sessions::home().as_deref())
    {
        input["program"] = program.into();
        if let Here::Session(session) = here {
            input["session"] = session.into();
        }
    }
    let full = input["full"] == true;
    let lines = format == Format::Text && !full && text::row_type(command.returns).is_some_and(text::is_line);
    if input["limit"].is_null() && let Some(limit) = if lines { Some(100) } else { command.cli_limit() } {
        input["limit"] = limit.into();
    }
    if command.param("byte_limit").is_some() && input["byte_limit"].is_null() {
        // The daemon counts whole records. These lines are much shorter, and a list of tickets has no descriptions.
        let titles = command.path == "ticket list" && !full && fields.is_none();
        input["byte_limit"] = json!(registry::CLI_PAGE_BYTES * if lines { 10 } else if titles { 2 } else { 1 });
    }
    if command.short_answer().is_some() {
        // The daemon already returns the full record. Presentation must not change
        // the request or its idempotency key, including when using an older daemon.
        input.as_object_mut().expect("validated arguments are an object").remove("full");
    }
    let op = command.op();
    let files: Vec<String> = matches.try_get_many::<String>("file").ok().flatten().into_iter().flatten().cloned().collect();
    let upload = (!files.is_empty()).then(|| crate::attachments::encode(&input, &files)).transpose()?;
    let daemon = client.start()?;
    let origin = daemon["url"].as_str().ok_or_else(|| internal("missing daemon URL"))?;
    for other in &link_origins {
        links::check_origin(other, origin)?;
    }
    let request = |args: &Value| {
        if let Some(bytes) = &upload {
            client.upload_at(origin, &op, &identity.token, args, bytes)
        } else {
            client.call_at(origin, &op, Some(&identity.token), args)
        }
    };
    let mut result = if command.path == "ticket comments" && input["order"].is_null() {
        let mut descending = input.clone();
        descending["order"] = "desc".into();
        match request(&descending) {
            // A cursor issued before the CLI default changed may belong to the
            // original ascending query. Let the daemon validate it against that query.
            Err(e) if input["cursor"].is_string() && e.code == "INVALID_INPUT" && e.extra.get("argument").is_some_and(|a| a == "cursor") => request(&input),
            result => result,
        }
    } else {
        request(&input)
    }.map_err(|e| identity.explain(e))?;
    if command.path == "session link" && result["linked"] == true {
        client.claim_opencode_worker(&daemon, &identity.token);
    }
    call.preview_text(&mut result, full);
    let kind = command.returns.split(" & ").next().unwrap_or_default();
    if result["dry_run"] != true {
        links::add_url(&mut result, kind, origin);
    }
    if command.path == "auth whoami" {
        call.name_space(&mut result)?;
    }
    call.shorten_answer(&mut result, full);
    call.say_what_is_missing(&mut result);
    call.print(&mut result, full)
}

/// Name the field that was probably meant.
fn unknown_field(field: &str, known: &[&str]) -> Error {
    const SAME: &[&[&str]] = &[
        &["status", "state", "stage", "column"], &["author", "from", "sender", "by", "creator", "created_by", "username", "name"],
        &["body", "text", "content", "message", "preview", "description"], &["assignee", "assigned", "owner", "assignees"],
        &["closed", "closed_at", "done", "open", "resolved", "finished"], &["time", "date", "at", "created", "created_at"],
        &["updated", "modified", "changed_at", "updated_at"], &["link", "address", "href", "url"], &["type", "kind", "reason", "reasons"],
        &["labels", "tag", "tags"], &["pr", "pull_request", "pull_requests", "prs"],
    ];
    let mut meant: Vec<&str> = SAME.iter().filter(|same| same.contains(&field)).flat_map(|same| same.iter())
        .filter(|name| known.contains(name)).copied().collect();
    if meant.is_empty() {
        meant = known.iter().filter(|name| field.len() > 2 && (name.starts_with(field) || name.ends_with(field) || field.starts_with(*name))).copied().collect();
    }
    let hint = match (field, &meant[..]) {
        ("data" | "groups" | "notifications" | "next_cursor" | "remaining", _) => " `--fields` selects fields of each item. The list around the items is always there.".to_owned(),
        (_, []) => String::new(),
        (_, meant) => format!(" Use {}.", meant.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(" or ")),
    };
    invalid(format!("There is no field `{field}`.{hint}")).with("fields", json!(known))
}

fn env_setting(name: &str) -> Res<Option<String>> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(|v| {
        v.into_string().map_err(|_| invalid(format!("{name} must be UTF-8.")))
    }).transpose()
}

fn shorten(record: &mut Value, field: &str) {
    if let Some(text) = record[field].as_str() {
        let (preview, truncated) = crate::store::preview(text, false);
        if truncated {
            record[field] = preview.into();
            record["truncated"] = true.into();
        }
    }
}

fn shorten_notice(item: &mut Value, limit: usize) {
    if let Some(content) = item["content"].as_str() {
        let (preview, clipped) = crate::store::preview_at(content, limit);
        if clipped {
            item["content"] = preview.into();
            item["truncated"] = true.into();
        }
    }
}

impl Call<'_> {
    fn has(&self, name: &str) -> Option<&String> {
        self.matches.try_get_one::<String>(name).ok().flatten()
    }

    /// Gather arguments from the command line, `--json` and `--body-file`.
    fn input(&self) -> Res<Value> {
        let from_stdin = |name| self.has(name).is_some_and(|v| v == "-");
        if from_stdin("json") && from_stdin("body-file") {
            return Err(invalid("Only one of --json and --body-file can read standard input."));
        }
        let mut input = match self.has("json") {
            Some(text) => {
                let text = if text == "-" { stdin()? } else { text.clone() };
                match serde_json::from_str(&text) {
                    Ok(Value::Object(map)) => map,
                    Ok(_) => return Err(invalid("--json must be an object.")),
                    Err(e) => return Err(invalid(format!("--json is not valid JSON: {e}"))),
                }
            }
            None => Map::new(),
        };
        let mut add = |name: &str, value: Value| match input.insert(name.into(), value) {
            Some(_) => Err(invalid(format!("`{name}` was given twice."))),
            None => Ok(()),
        };
        for p in &self.command.params {
            if p.kind == Kind::Flag {
                if self.matches.get_flag(p.name) {
                    add(p.name, true.into())?;
                }
            } else if p.kind == Kind::Ids && p.positional {
                if let Some(ids) = self.matches.get_many::<String>(p.name) {
                    add(p.name, ids.cloned().collect::<Vec<_>>().join(",").into())?;
                }
            } else if let Some(text) = self.matches.get_one::<String>(p.name).into_iter()
                .chain(p.also_option.then(|| self.matches.get_one::<String>(&option_id(p.name))).flatten()).next()
            {
                if p.also_option && self.matches.contains_id(p.name) && self.matches.contains_id(&option_id(p.name)) {
                    return Err(invalid(format!("Give `{}` one time: as an argument or with --{}.", p.name, flag(p.name))));
                }
                // Text is permanent, so a misspelt option must not become a post.
                if p.positional && p.kind == Kind::Text && let Some(name) = option_name(text) {
                    return Err(if sends_feedback() { feedback_usage() } else { no_option(&format!("--{name}")) });
                }
                let value = if matches!(p.kind, Kind::JsonList(..)) {
                    serde_json::from_str(text).map_err(|e| invalid(format!("`{}` needs a JSON array: {e}.", p.name)))?
                } else {
                    let number = matches!(p.kind, Kind::Id | Kind::Int(..)).then(|| text.parse::<i64>().ok()).flatten();
                    number.map_or(json!(text), Value::from)
                };
                add(p.name, value)?;
            }
        }
        if let (Some(path), Some(p)) = (self.has("body-file"), self.command.text_param()) {
            let text = if path == "-" { stdin()? } else { std::fs::read_to_string(path).map_err(|e| {
                if sends_feedback() { feedback_usage() } else { invalid(format!("Cannot read {path}: {e}")) }
            })? };
            add(p.name, text.into())?;
        }
        if let Some(key) = self.has("idempotency-key") {
            add("idempotency_key", key.as_str().into())?;
        }
        if self.command.effect == Effect::Write && self.matches.get_flag("dry-run") {
            add("dry_run", true.into())?;
        }
        Ok(input.into())
    }

    /// The daemon has its own working directory, so send it absolute paths.
    fn absolute(&self, mut input: Value) -> Res<Value> {
        if let Some(path) = input["path"].as_str() {
            input["path"] = std::path::absolute(path)?.to_string_lossy().into();
        }
        if self.command.path == "ticket work set" && (input["repo"].is_string() || input["branch"].is_string()) {
            let repo = std::path::absolute(input["repo"].as_str().unwrap_or("."))?;
            input["repo"] = repo.into_os_string().into_string().map_err(|_| invalid("The repository path is not UTF-8."))?.into();
        }
        Ok(input)
    }

    /// Say which space answered. A shell that lost LALIA_HOME uses the default one.
    fn name_space(&self, result: &mut Value) -> Res<()> {
        let client = self.client()?;
        if !client.is_remote() {
            let inbox = result.as_object_mut().and_then(|map| map.shift_remove("inbox"));
            result["home"] = client.home.0.to_string_lossy().into();
            if let Some(inbox) = inbox {
                result["inbox"] = inbox;
            }
        }
        Ok(())
    }

    fn client(&self) -> Res<Client> {
        Client::new(Home::from_env()?, self.timeout)
    }

    fn fields(&self) -> Option<Vec<&str>> {
        self.fields.map(|f| f.split(',').map(str::trim).collect())
    }

    /// Refuse misspelt fields before doing anything.
    fn check_fields(&self) -> Res<()> {
        if self.command.returns == "passcode_reset" && self.fields().is_some_and(|fields| !fields.contains(&"passcode")) {
            return Err(invalid("The reset result must include the passcode; it is shown only once."));
        }
        let mut types: Vec<&str> = self.command.returns.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
        if self.command.path == "wait" {
            types.push("notification");
        }
        let known: Vec<&str> = registry::TYPES.iter().filter(|t| types.contains(&t.0)).flat_map(|t| t.1).map(|f| f.0).chain(["inbox"]).collect();
        match self.fields().into_iter().flatten().find(|f| !known.contains(f)) {
            Some(field) => Err(unknown_field(field, &known)),
            None => Ok(()),
        }
    }

    fn preview_text(&self, result: &mut Value, full: bool) {
        if self.command.path == "ticket comments" && !full {
            result["data"].as_array_mut().into_iter().flatten().for_each(|comment| shorten(comment, "body"));
        }
        if let Some(field) = self.command.write_preview()
            && !full
        {
            let record = if result["dry_run"] == true { &mut result["preview"] } else { &mut *result };
            shorten(record, field);
        }
        // A list is for finding a ticket. `ticket view` has the text.
        if self.command.path == "ticket list" && !full && self.fields().is_none() {
            for fields in result["data"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
                fields.retain(|name, _| !matches!(name.as_str(), "description" | "truncated"));
            }
        }
        if self.command.path == "ticket view" {
            if !full && let Some(description) = result["description"].as_str() {
                let (preview, clipped) = crate::store::preview_at(description, 4000);
                if clipped {
                    result["description"] = preview.into();
                    result["truncated"] = true.into();
                }
            }
            // Only the corrections and the newest other comments are in this answer.
            let corrections = result["corrections"].as_array().map_or(0, Vec::len);
            if let Some(oldest) = result["comments"].as_array().filter(|shown| result["comment_count"].as_u64() > Some((shown.len() + corrections) as u64)).and_then(|shown| shown.last()) {
                result["older_comments"] = format!("lalia ticket comments {} --full --before {}", result["id"], oldest["id"]).into();
            }
            for list in ["corrections", "comments"] {
                for comment in result.get_mut(list).and_then(Value::as_array_mut).into_iter().flatten() {
                    self.expansion(comment, "comment");
                }
            }
        }
        let kind = self.command.returns.strip_prefix("page<").and_then(|s| s.strip_suffix('>'))
            .or_else(|| self.command.returns.split(" & ").next()).unwrap_or_default();
        if let Some(rows) = result.get_mut("data").and_then(Value::as_array_mut) {
            for row in rows {
                self.expansion(row, kind);
            }
        } else if let Some(preview) = result.get_mut("preview") {
            self.expansion(preview, kind);
        } else {
            self.expansion(result, kind);
        }
    }

    /// After a write, leave only what the next step needs.
    fn shorten_answer(&self, result: &mut Value, full: bool) {
        let Some(fields) = self.command.short_answer().filter(|_| !full && self.fields().is_none()) else { return };
        let changed = self.command.changed_fields();
        let record = if result["dry_run"] == true { &mut result["preview"] } else { &mut *result };
        let Some(record) = record.as_object_mut() else { return };
        let keep = |name: &str, value: &Value| match value {
            Value::Null => changed.contains(&name),
            Value::Array(items) => !items.is_empty() || name == "notified" || changed.contains(&name),
            _ => true,
        };
        let mut old = std::mem::take(record);
        for name in fields.into_iter().chain(["inbox"]) {
            if let Some(value) = old.remove(name).filter(|value| keep(name, value)) {
                record.insert(name.into(), value);
            }
        }
        for column in record.get_mut("columns").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
            column.retain(|name, _| matches!(name.as_str(), "id" | "name" | "finished"));
        }
    }

    fn expansion(&self, item: &mut Value, kind: &str) {
        if kind == "notification" && let Some(id) = item["question_answer"]["request_id"].as_i64() {
            item["command"] = format!("lalia direct question {id}").into();
            return;
        }
        if kind == "notification" && item["source"]["kind"] == "direct" {
            item["answer"] = format!("lalia direct send {} \"<text>\"", item["from"].as_str().unwrap_or_default()).into();
        }
        if item["truncated"] != true && kind != "hit" && item["changes_left"].is_null() {
            return;
        }
        let (kind, id) = match kind {
            "hit" => (item["kind"].as_str().unwrap_or_default(), item["id"].as_i64()),
            "activity_item" if item["message_id"].is_i64() => ("message", item["message_id"].as_i64()),
            "activity_item" if item["comment_id"].is_i64() => ("comment", item["comment_id"].as_i64()),
            "activity_item" => ("ticket", item["ticket_id"].as_i64()),
            kind => (kind, item["id"].as_i64()),
        };
        let Some(id) = id else { return };
        let action = match kind {
            "notification" => format!("inbox view {id}"),
            "ticket" => format!("ticket view {id} --full"),
            "message" | "comment" => format!("{kind} view {id}"),
            _ => return,
        };
        item["command"] = format!("lalia {action}").into();
    }

    /// At the start of the answer, because a program often reads only the rows.
    fn say_what_is_missing(&self, result: &mut Value) {
        if self.format == Format::Text || !result["next_cursor"].is_string() {
            return;
        }
        let left = result["remaining"].as_i64().map_or("More rows are".into(), |left| if left == 1 { "1 more row is".into() } else { format!("{left} more rows are") });
        let more = format!("{left} not in this answer. To get them, repeat the command with --cursor and the value of `next_cursor`.");
        if let Some(fields) = result.as_object_mut() {
            fields.shift_insert(0, "more".into(), more.into());
        }
    }

    fn print(&self, result: &mut Value, full: bool) -> Res<()> {
        // A program shows standard error to its agent too. So the code still reaches the log
        // if the agent keeps its login out of it.
        if matches!(self.command.path, "auth register" | "session link") && let Some(code) = result["link_code"].as_str()
            && (self.format != Format::Json || self.fields().is_some() || !same_output())
        {
            eprintln!("{}", json!({ "link_code": code }));
        }
        if let Some(fields) = self.fields() {
            let keep = |v: &mut Value| {
                if let Some(map) = v.as_object_mut() {
                    map.retain(|k, value| fields.contains(&k.as_str()) || k == "inbox"
                        || (self.command.path == "listen" && k == "id")
                        || (self.command.path == "auth register" && k == "notice")
                        || (matches!(self.command.path, "init" | "auth register" | "auth migrate" | "auth rotate")
                            && matches!(k.as_str(), "login" | "login_file" | "passcode") && value.is_string()));
                }
            };
            match result {
                Value::Object(map) if map.contains_key("next_cursor") => map["data"].as_array_mut().into_iter().flatten().for_each(keep),
                Value::Object(map) if map.contains_key("groups") => {
                    for group in map["groups"].as_array_mut().into_iter().flatten() {
                        group["notifications"].as_array_mut().into_iter().flatten().for_each(keep);
                    }
                }
                Value::Object(map) if map.contains_key("preview") => keep(&mut map["preview"]),
                _ => keep(result),
            }
        }
        line(&self.render(result, full));
        Ok(())
    }

    fn render(&self, result: &Value, full: bool) -> String {
        if self.command.path == "listen" {
            if self.format == Format::Text {
                return text::listen_batch(result);
            }
            // The JSON stream keeps one notification per line, in notification ID order.
            let mut items = result["groups"].as_array().into_iter().flatten()
                .flat_map(|group| group["notifications"].as_array().into_iter().flatten()).collect::<Vec<_>>();
            items.sort_unstable_by_key(|item| item["id"].as_i64());
            let mut remaining = result["remaining"].as_i64().unwrap_or_default() + items.len() as i64;
            return items.into_iter().map(|item| {
                remaining -= 1;
                let mut item = item.clone();
                item["remaining"] = remaining.into();
                match self.format {
                    Format::Pretty => format!("{item:#}"),
                    _ => item.to_string(),
                }
            }).collect::<Vec<_>>().join("\n");
        }
        match self.format {
            Format::Json => result.to_string(),
            Format::Pretty => format!("{result:#}"),
            Format::Text if self.command.effect == Effect::Write || self.command.short_answer().is_some() => text::render_fields(self.command.returns, result),
            Format::Text => text::render(self.command.returns, result, full),
        }
    }

    fn local(&self, args: Args) -> Res<()> {
        let done = match self.command.path {
            "guide" => {
                let guide = include_str!("guide.md");
                line(match args.opt("format") {
                    Some("skill") => guide,
                    _ => guide.splitn(3, "---\n").nth(2).unwrap_or(guide).trim_start(),
                }.trim_end());
                return Ok(());
            }
            "schema" => {
                let words: Vec<_> = ["resource", "action", "subaction"].iter().filter_map(|n| args.opt(n)).flat_map(|w| w.split(['.', ' '])).collect();
                line(&registry::schema(&words)?.to_string());
                return Ok(());
            }
            "serve" => return crate::daemon::serve(&Home::from_env()?, args.opt_int("port").map(|p| p as u16)),
            "version" => json!({ "version": crate::VERSION, "schema": crate::VERSION, "stable": false }),
            "file save" => {
                let mut client = self.client()?;
                let who = Identity::resolve(&mut client, self)?;
                let path = std::path::absolute(args.str("path"))?;
                let bytes = client.download(&who.token, args.id()).map_err(|error| who.explain(error))?;
                crate::attachments::save(&path, &bytes, args.flag("overwrite"))?;
                json!({ "id": args.id(), "path": path.to_string_lossy(), "size": bytes.len() })
            }
            "status" => self.status()?,
            "start" => {
                self.client()?.start()?;
                self.status()?
            }
            "stop" => self.stop()?,
            "ui" => self.ui(args.flag("no_open"))?,
            "open" => {
                let link = links::Link::parse(args.str("link"))?;
                let mut client = self.client()?;
                let identity = Identity::resolve(&mut client, self)?;
                let daemon = client.start()?;
                let origin = daemon["url"].as_str().ok_or_else(|| internal("missing daemon URL"))?;
                link.check_origin(origin)?;
                links::open(&link, origin, |op, args| client.call_at(origin, op, Some(&identity.token), args))
                    .map_err(|e| identity.explain(e))?
            }
            "init" => self.init(args.str("username"))?,
            "backup" => {
                let client = self.client()?;
                if client.is_remote() {
                    return Err(invalid("Unset LALIA_URL to back up the local database."));
                }
                if !client.home.database().is_file() {
                    return Err(crate::error::not_found("Local Lalia database"));
                }
                let path = std::path::absolute(args.str("path"))?;
                client.control(&client.start()?, "backup", &json!({ "path": path.to_str().ok_or_else(|| invalid("The backup path must be UTF-8."))? }))?
            }
            "recover-admin" => {
                let client = self.client()?;
                if client.is_remote() {
                    return Err(invalid("Unset LALIA_URL before recovering a local administrator."));
                }
                let _lock = client.home.recovery_lock()?;
                crate::store::Store::open(&client.home.database())?.recover_admin(args.str("username"))?
            }
            "auth register" => self.register(&args)?,
            "auth migrate" => self.migrate(&args)?,
            "auth rotate" => self.rotate()?,
            "wait" | "listen" => return self.wait(&args),
            other => return Err(internal(format!("`{other}` is not implemented"))),
        };
        let mut done = done;
        self.shorten_answer(&mut done, args.flag("full"));
        self.print(&mut done, args.flag("full"))
    }

    // Daemon

    fn status(&self) -> Res<Value> {
        let client = self.client()?;
        let info = client.running();
        let bytes = |suffix: &str| std::fs::metadata(format!("{}{suffix}", client.home.database().display())).map_or(0, |m| m.len());
        let state = info.as_ref().and_then(|i| client.control(i, "state", &json!({})).ok());
        let get = |key: &str| info.as_ref().map_or(Value::Null, |i| i[key].clone());
        Ok(json!({
            "running": info.is_some(), "url": get("url"), "pid": get("pid"), "version": get("version"), "cli_version": crate::VERSION,
            "home": client.home.0.to_string_lossy(), "database_bytes": bytes("") + bytes("-wal"),
            "initialized": state.map_or(Value::Null, |s| s["initialized"].clone()),
        }))
    }

    fn stop(&self) -> Res<Value> {
        let client = self.client()?;
        let Some(info) = client.running() else {
            return Ok(json!({ "stopped": false }));
        };
        client.control(&info, "stop", &json!({}))?;
        let deadline = Instant::now() + Duration::from_secs(10);
        // The lock is free once the process has really gone.
        while files::open_private(&client.home.lock(), false)?.try_lock_shared().is_err() {
            // Another command may already have started a new one.
            if client.running().is_some_and(|now| now["pid"] != info["pid"]) {
                break;
            }
            if Instant::now() > deadline {
                return Err(Error::new("TIMEOUT", "The daemon is still shutting down."));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(json!({ "stopped": true }))
    }

    fn ui(&self, no_open: bool) -> Res<Value> {
        let info = self.client()?.start()?;
        let url = info["url"].as_str().unwrap_or_default();
        let wsl = std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|v| v.to_lowercase().contains("microsoft"));
        let opener = if cfg!(target_os = "macos") { "open" } else if wsl { "explorer.exe" } else { "xdg-open" };
        let quiet = std::process::Stdio::null;
        let opened = !no_open && std::process::Command::new(opener).arg(url).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn().is_ok();
        Ok(json!({ "url": url, "opened": opened }))
    }

    fn init(&self, username: &str) -> Res<Value> {
        let mut client = self.client()?;
        if client.is_remote() {
            return Err(invalid("Unset LALIA_URL to initialise a local instance."));
        }
        let info = client.start()?;
        let created = client.control(&info, "init", &json!({ "username": username }))?;
        if let Some(token) = created["token"].as_str() {
            client.end_on_drop(token);
        } else {
            // An existing user became the administrator; their credentials are unchanged.
            return Ok(json!({ "username": created["user"]["username"], "user": created["user"], "passcode": null, "login": null, "next": null }));
        }
        Ok(registration(created))
    }

    // Identity

    fn login_folder(&self, args: &Args) -> Res<Option<login_file::Folder>> {
        if self.login_file.is_some() {
            return Err(invalid("This command makes a new login. To save it in a file, use --save-login <folder>."));
        }
        args.opt("save_login").map(login_file::Folder::prepare).transpose()
    }

    fn register(&self, args: &Args) -> Res<Value> {
        let human = args.flag("human");
        let input = if human {
            if args.opt("model").is_some() {
                return Err(invalid("People do not have a model. Remove `--model`.").with("argument", "model"));
            }
            if args.opt("save_login").is_some() {
                return Err(invalid("Only an agent can save its login. Remove `--save-login`.").with("argument", "save_login"));
            }
            if args.opt("started_by").is_some() {
                return Err(invalid("Only an agent has a creator. Remove `--started-by`.").with("argument", "started_by"));
            }
            json!({ "username": args.str("role"), "human": true })
        } else {
            let (program, session) = match programs::here(crate::agent_sessions::home().as_deref()) {
                Some((program, Here::Session(session))) => (Some(program), Some(session)),
                Some((program, Here::Code)) => (Some(program), None),
                None => (None, None),
            };
            json!({ "role": args.str("role"), "model": crate::store::normalize_model(args.opt("model"))?,
                "started_by": args.opt("started_by"), "program": program, "session": session })
        };
        let mut client = self.client()?;
        let folder = self.login_folder(args)?;
        let mut created = client.call("auth.register", None, &input)?;
        if let Some(token) = created["token"].as_str() {
            client.end_on_drop(token);
        }
        if created["linked"].is_null() && created["note"].is_null()
            && let Some(hint) = input["program"].as_str().and_then(programs::opencode_registration_hint)
        {
            created["note"] = hint.into();
        }
        let mut output = save_login(registration(created), folder);
        self.name_space(&mut output)?;
        Ok(output)
    }

    fn migrate(&self, args: &Args) -> Res<Value> {
        let client = self.client()?;
        if client.is_remote() {
            return Err(invalid("Unset LALIA_URL before migrating local profiles."));
        }
        if self.matches.get_flag("login-stdin") {
            return Err(invalid("Use --passcode-stdin to supply the old passcode."));
        }
        if args.flag("finish") {
            if self.profile.is_some() || args.flag("passcode_stdin") || args.opt("save_login").is_some() {
                return Err(invalid("Use --finish without a username, passcode or login folder."));
            }
            let admin = client.control(&client.start()?, "migration-admins", &json!({}))?;
            let admin = admin.as_array().ok_or_else(|| internal("Missing administrator names."))?;
            let removed = client.home.finish_migration(admin, args.flag("include_admins"))?;
            return Ok(json!({ "removed": removed }));
        }
        if args.flag("include_admins") {
            return Err(invalid("Use --include-admins only with --finish."));
        }
        let name = self.profile.map(|name| name.trim_start_matches('@'))
            .filter(|name| valid_login_name(name)).ok_or_else(|| invalid("Give only your old username with --as."))?;
        if client.call("auth.human", None, &json!({ "username": name }))?["human"] == true {
            return Err(invalid("People keep their passcode, so there is nothing to migrate. Use --as with your username and type the passcode."));
        }
        if !args.flag("passcode_stdin") && !io::stdin().is_terminal() {
            return Err(Error::new("AUTH_REQUIRED", "Add --passcode-stdin, and give your old passcode as standard input."));
        }
        let passcode = if args.flag("passcode_stdin") { stdin()? } else { hidden_passcode("Old passcode: ")? };
        let folder = self.login_folder(args)?;
        if let Some(folder) = &folder {
            folder.require_free(name)?;
        }
        let created = client.call("auth.migrate", None, &json!({ "username": name, "passcode": passcode.trim() }))?;
        let mut output = save_login(registration(created), folder);
        if output["user"]["admin"] != true && let Err(error) = client.home.remove_legacy_profile(name) {
            let earlier = output["warning"].as_str().map_or(String::new(), |warning| format!("{warning} "));
            output["warning"] = format!("{earlier}The login changed, but the legacy profile was not removed: {}", error.message).into();
        }
        Ok(output)
    }

    fn rotate(&self) -> Res<Value> {
        let mut client = self.client()?;
        let identity = Identity::resolve(&mut client, self)?;
        let created = client.call("auth.rotate", Some(&identity.token), &json!({}))?;
        if let Some(token) = created["token"].as_str() {
            client.end_on_drop(token);
        }
        Ok(registration(created))
    }

    // Delivery

    /// `wait` ends after the first batch, `listen` goes on.
    fn wait(&self, args: &Args) -> Res<()> {
        if args.flag("codex_wake") {
            return self.listen_codex(args);
        }
        let listens = self.command.path == "listen";
        let deadline = args.opt_int("timeout").map(|s| Instant::now() + Duration::from_secs(s as u64));
        let mut feed = Feed::open(self, args, deadline)?;
        let marked = args.0.get("read").map(|ids| {
            feed.client.call_running("inbox.acknowledge", Some(&feed.identity.token), &json!({ "ids": ids }), feed.client.timeout)
                .map(|reply| reply["marked"].clone()).map_err(|e| feed.identity.explain(e))
        }).transpose()?;
        let snapshot = args.flag("include_unread");
        let replay = args.opt_int("after").is_some() || snapshot;
        let mut query = match args.opt_int("after") {
            Some(after) => {
                feed.after = after;
                json!({ "after": after })
            }
            None if snapshot => json!({ "unread": true }),
            None => json!({ "unread": true, "fresh": true, "direct": args.flag("direct"), "collect": args.opt_int("collect").unwrap_or(0) }),
        };
        query["whole"] = (!listens || !replay).into();
        if listens {
            query["stream"] = true.into();
        } else {
            query["once"] = true.into();
        }
        // Older daemons treat `all` as unbounded. Use the paged request.
        query["limit"] = 50.into();
        let mut hold = 0;
        let mut snapshot_end = None;
        loop {
            query["hold"] = hold.into();
            if let Some(left) = deadline.filter(|_| query["fresh"] == true).map(|d| d.saturating_duration_since(Instant::now())) {
                query["within"] = left.as_secs().into();
            }
            let mut found = match feed.ask(query.clone(), hold) {
                Ok(found) => found,
                // A daemon that is older than this command: every unread item ends the wait.
                Err(e) if e.extra.contains_key("accepts") && query["whole"] == true && !listens => {
                    for name in ["whole", "fresh", "direct", "collect", "within", "started"] {
                        query.as_object_mut().expect("the query is an object").remove(name);
                    }
                    continue;
                }
                Err(e) => return Err(match &marked {
                    Some(marked) => e.with("marked", marked.clone()),
                    None => e,
                }),
            };
            if query["fresh"] == true {
                if listens {
                    query["seen"] = found["high_water"].clone();
                } else if query["started"].is_null() {
                    query["started"] = found["now"].clone();
                }
            }
            if listens {
                found["inbox"].take();
            }
            let remaining = found["remaining"].as_i64().unwrap_or_default();
            if snapshot && query["unread"] == true {
                let end = found["high_water"].as_i64().unwrap_or_default();
                snapshot_end = Some(end);
                query["before"] = end.saturating_add(1).into();
                query["unread_at"] = found["now"].clone();
                query.as_object_mut().unwrap().remove("unread");
            }
            let data = found["data"].as_array_mut().ok_or_else(|| internal("The inbox batch has no notification array."))?;
            if !data.is_empty() {
                let items = std::mem::take(data);
                let (ids, mut answer) = self.wait_batch(items, remaining, replay, marked.clone(), &mut found);
                if listens {
                    if replay {
                        query["after"] = answer["next_after"].clone();
                    } else if answer["remaining"] == 0 {
                        query.as_object_mut().unwrap().remove("through");
                    } else if found["wakes"].as_u64().unwrap_or(0) > 0 {
                        // Finish delivering the items that came with this wake, even if
                        // only deferred items remain after the first batch.
                        query["through"] = found["high_water"].clone();
                    }
                }
                self.print(&mut answer, false)?;
                if listens {
                    if !replay {
                        feed.call("inbox.delivered", &json!({ "ids": ids }), feed.client.timeout)?;
                    }
                    if self.format == Format::Text {
                        std::thread::sleep(LISTEN_PAUSE);
                    }
                    continue;
                }
                if query["fresh"] == true {
                    // Only now does the agent have them. If this fails, they come again.
                    let _ = feed.client.call_running("inbox.delivered", Some(&feed.identity.token), &json!({ "ids": ids }), feed.client.timeout);
                }
                return Ok(());
            }
            if let Some(end) = snapshot_end.take() {
                let query = query.as_object_mut().unwrap();
                query.remove("before");
                query.remove("unread_at");
                query.insert("after".into(), end.into());
            }
            hold = match deadline.map(|d| d.saturating_duration_since(Instant::now())) {
                Some(left) if left.is_zero() => return Err(match marked {
                    Some(marked) => feed.timed_out().with("marked", marked),
                    None => feed.timed_out(),
                }),
                // The daemon counts whole seconds, so look once more after the last part.
                Some(left) if left.as_secs() == 0 => {
                    std::thread::sleep(left);
                    0
                }
                Some(left) => left.as_secs().min(25),
                None => 25,
            };
        }
    }

    fn listen_codex(&self, args: &Args) -> Res<()> {
        const PASSIVE: &str = "If no listener is running, use `lalia wait --direct` with the same login to wait passively.";
        const CHECK_INBOX: &str = "Run `lalia inbox` with the same login first and check the thread. If no listener is running, use `lalia wait --direct` to wait passively.";
        let startup = |error: Error| error.with("hint", PASSIVE);
        let check_inbox = |error: Error| error.with("hint", CHECK_INBOX);
        if args.opt_int("after").is_some() || args.flag("include_unread") {
            return Err(startup(invalid("Use --codex-wake without --after or --include-unread. Run `lalia inbox` to read earlier notifications.")));
        }
        let Some(("codex", Here::Session(thread))) = programs::here(crate::agent_sessions::home().as_deref()) else {
            return Err(startup(invalid("Run `listen --codex-wake` from the Codex thread you want Lalia to wake.")));
        };
        let mut feed = Feed::open(self, args, None).map_err(startup)?;
        feed.check_codex(&thread).map_err(startup)?;
        let wake = programs::CodexWake::open(&feed.client.home.0, thread.clone()).map_err(startup)?;
        let mut query = json!({
            "unread": true, "fresh": true, "stream": true, "undelivered": true,
            "direct": args.flag("direct"), "collect": args.opt_int("collect").unwrap_or(0), "limit": 50,
        });
        let mut hold = 0;
        loop {
            query["hold"] = hold.into();
            let batch = feed.ask(query.clone(), hold)?;
            hold = 25;
            let count = batch["wakes"].as_u64().ok_or_else(|| internal("The inbox batch has no actionable notification count."))?;
            if count == 0 {
                continue;
            }
            let ids: Vec<i64> = batch["data"].as_array().into_iter().flatten().map(|item| item["id"].as_i64())
                .collect::<Option<_>>().filter(|ids: &Vec<i64>| !ids.is_empty())
                .ok_or_else(|| internal("The inbox batch has no notification IDs."))?;
            feed.check_codex(&thread).map_err(check_inbox)?;
            wake.send().map_err(check_inbox)?;
            // The records stay unread. If Lalia needs to reconnect, retry saving
            // delivery while this listener owns the lock. Do not send to Codex again.
            feed.call("inbox.delivered", &json!({ "ids": ids }), feed.client.timeout).map_err(|error| {
                error.with("hint", format!("Codex accepted the wake. {CHECK_INBOX}"))
            })?;
        }
    }

    fn wait_batch(&self, mut items: Vec<Value>, mut remaining: i64, replay: bool, marked: Option<Value>, found: &mut Value) -> (Vec<Value>, Value) {
        let watched = self.command.path == "listen" && self.format == Format::Text;
        let space = if watched { LISTEN_BYTES } else { WAIT_BYTES };
        let inbox = found["inbox"].take();
        for item in &mut items {
            self.expansion(item, "notification");
        }
        let mut whole = true;
        loop {
            let mut shown = items.clone();
            shown.sort_by_key(|item| item["id"].as_i64());
            let ids = shown.iter().map(|item| item["id"].clone()).collect();
            let next_after = if replay { items.last().and_then(|item| item["id"].as_i64()) } else { None };
            let mut answer = json!({ "groups": group_notifications(shown), "remaining": remaining,
                "next_after": next_after });
            if !inbox.is_null() {
                answer["inbox"] = inbox.clone();
            }
            if let Some(marked) = &marked {
                answer["marked"] = marked.clone();
            }
            if found["unhandled"].as_array().is_some_and(|ids| !ids.is_empty()) {
                answer["unhandled"] = found["unhandled"].clone();
            }
            if self.render(&answer, false).len() < space {
                return (ids, answer);
            }
            if std::mem::take(&mut whole) {
                for item in &mut items {
                    shorten_notice(item, crate::store::STREAM_PREVIEW);
                    self.expansion(item, "notification");
                }
            } else if items.len() > 1 {
                items.pop();
                remaining += 1;
            } else {
                // Escaped text or multi-byte characters can overflow the byte
                // budget even when there is just one 2,000-character notice.
                let characters = items[0]["content"].as_str().unwrap_or_default().chars().count();
                if characters == 0 {
                    if watched && items[0].get("files").is_some() {
                        items[0].as_object_mut().unwrap().remove("files");
                        items[0]["truncated"] = true.into();
                        self.expansion(&mut items[0], "notification");
                        continue;
                    }
                    return (ids, answer);
                }
                shorten_notice(&mut items[0], characters / 2);
                self.expansion(&mut items[0], "notification");
            }
        }
    }
}

fn group_notifications(data: Vec<Value>) -> Vec<Value> {
    let mut groups: Vec<Value> = Vec::new();
    let mut positions = HashMap::new();
    for mut notification in data {
        let current_channel = notification.as_object_mut().and_then(|n| n.remove("current_channel"));
        let source = &notification["source"];
        let (field, key) = match source["kind"].as_str() {
            Some("ticket") => ("ticket_id", source["id"].clone()),
            Some("comment") => ("ticket_id", source["ticket_id"].clone()),
            Some("direct") => ("direct", notification["from"].clone()),
            Some("agent") => ("agent", source["agent"].clone()),
            _ => ("channel", current_channel.unwrap_or_else(|| source["channel"].clone())),
        };
        let position = *positions.entry((field, key.clone())).or_insert_with(|| {
            let position = groups.len();
            groups.push(json!({ field: key, "notifications": [] }));
            position
        });
        groups[position]["notifications"].as_array_mut().expect("group contains an array").push(notification);
    }
    groups
}

/// A resumable read of one inbox. It survives daemon restarts because the position is
/// ours and every notification is stored.
struct Feed {
    client: Client,
    identity: Identity,
    types: Option<Value>,
    after: i64,
    connected: bool,
    deadline: Option<Instant>,
}

impl Feed {
    fn open(call: &Call, args: &Args, deadline: Option<Instant>) -> Res<Self> {
        let mut client = call.client()?;
        let identity = Identity::resolve(&mut client, call)?;
        client.deadline = deadline;
        let daemon = client.start()?;
        if !identity.human {
            client.claim_opencode_worker(&daemon, &identity.token);
        }
        Ok(Self { client, identity, types: args.0.get("type").cloned(), after: 0, connected: false, deadline })
    }

    fn timed_out(&self) -> Error {
        Error::new("TIMEOUT", "Nothing arrived in time.").with("after", self.after)
    }

    fn check_codex(&mut self, thread: &str) -> Res<()> {
        let result = self.call("inbox.check-codex", &json!({ "session": thread }), self.client.timeout).map_err(|error| {
            if error.code == "NOT_FOUND" {
                Error::new("CONFLICT", "The Lalia daemon does not support Codex wakes yet. Update it to match this CLI.")
            } else {
                error
            }
        })?;
        if result["linked"] != true {
            return Err(Error::new("CONFLICT", "The current Codex thread is not linked to this Lalia login. Run `lalia session link` with your own login from this thread, then start the listener again."));
        }
        Ok(())
    }

    fn ask(&mut self, mut query: Value, hold: u64) -> Res<Value> {
        query["type"] = self.types.clone().unwrap_or(Value::Null);
        query["byte_limit"] = json!(WAIT_BYTES);
        let patience = Duration::from_secs(hold + query["collect"].as_u64().unwrap_or(0)) + self.client.timeout;
        self.call("inbox.next", &query, patience)
    }

    /// Call until there is an answer, reconnecting for as long as it takes or until the
    /// deadline. Even a deadline that is already due allows one short attempt.
    fn call(&mut self, op: &str, args: &Value, patience: Duration) -> Res<Value> {
        let mut pause = Duration::from_millis(100);
        loop {
            match self.client.call_running(op, Some(&self.identity.token), args, patience) {
                Ok(answer) => {
                    self.connected = true;
                    return Ok(answer);
                }
                Err(e) if e.code == "CONNECTION_FAILED" || (self.connected && matches!(e.code, "INTERNAL" | "STORAGE_FULL")) => {
                    let left = self.deadline.map_or(Duration::MAX, |d| d.saturating_duration_since(Instant::now()));
                    if left.is_zero() {
                        return Err(self.timed_out());
                    }
                    std::thread::sleep(pause.min(left));
                    pause = (pause * 2).min(Duration::from_secs(2));
                }
                Err(e) => return Err(self.identity.explain(e)),
            }
        }
    }
}

// Choosing who we are

struct Identity {
    token: String,
    human: bool,
}

impl Identity {
    fn resolve(client: &mut Client, call: &Call) -> Res<Self> {
        let from_stdin = call.matches.get_flag("login-stdin");
        // An agent program gives its own variables to all its sessions and subagents.
        let shared = ["LALIA_LOGIN", "LALIA_LOGIN_FILE"].into_iter()
            .find(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()) && programs::shares(crate::agent_sessions::home().as_deref(), name));
        if let Some(name) = shared.filter(|_| call.profile.is_none() && !from_stdin && call.login_file.is_none()) {
            return Err(Error::new("AUTH_REQUIRED", format!("{name} is set for the whole agent program, so another session can have the same login. \
                Give your own login with this command: use `--login-file <path>` or `--as <your-login>`.")));
        }
        let own = |name| if shared.is_some() { Ok(None) } else { env_setting(name) };
        let environment = own("LALIA_LOGIN")?;
        let named_file = own("LALIA_LOGIN_FILE")?;
        let given = [call.profile.is_some(), from_stdin, call.login_file.is_some(), environment.is_some(), named_file.is_some()];
        if given.into_iter().filter(|given| *given).count() > 1 {
            return Err(invalid("Use only one of --as, --login-stdin, --login-file, LALIA_LOGIN and LALIA_LOGIN_FILE."));
        }
        let value = if from_stdin {
            stdin()?.trim().to_string()
        } else if let Some(path) = call.login_file.or(named_file.as_ref()) {
            login_file::read(path)?
        } else {
            call.profile.cloned().or(environment).ok_or_else(login_required)?
        };
        let value = value.trim_start_matches('@');
        if let Some((name, passcode)) = split_login(value) {
            if !passcode.starts_with("lp_") && call.profile.is_none() {
                return Self::human(client, name, passcode);
            }
            return Ok(Self { token: value.into(), human: false });
        }
        if call.profile.is_some() && valid_login_name(value) && io::stdin().is_terminal()
            && client.call("auth.human", None, &json!({ "username": value }))?["human"] == true
        {
            let passcode = hidden_passcode("Passcode: ")?;
            return Self::human(client, value, &passcode);
        }
        Err(if valid_login_name(value) { passcode_missing(value) } else { login_required() })
    }

    fn human(client: &mut Client, name: &str, passcode: &str) -> Res<Self> {
        let session = client.call("auth.login", None, &json!({ "username": name, "passcode": passcode }))?;
        let token = session["token"].as_str().ok_or_else(|| internal("Missing sign-in token."))?;
        client.end_on_drop(token);
        Ok(Self { token: token.into(), human: true })
    }

    fn explain(&self, e: Error) -> Error {
        match e.code {
            "AUTH_REQUIRED" => e.with("hint", login_required().message),
            "INVALID_CREDENTIALS" => match self.token.split_once(':') {
                Some((name, passcode)) if !passcode.starts_with("lp_") => e.with("hint", format!(
                    "A passcode from before the upgrade works only one time, as standard input of `lalia auth migrate --as {name} --passcode-stdin`. It gives you a new login.")),
                _ => e,
            },
            _ => e,
        }
    }
}

fn login_required() -> Error {
    Error::new("AUTH_REQUIRED", format!(
        "Use your own username:passcode from registration. {} If you are new, run `lalia auth register <role> --model <model>`. \
         Do not use another agent's account.", crate::error::MIGRATE))
}

/// Explain a username without a passcode. The answer is the same for each name, so it says
/// nothing about which accounts exist or where an old passcode is.
fn passcode_missing(name: &str) -> Error {
    Error::new("AUTH_REQUIRED", format!(
        "`{name}` is a username without its passcode. Use your own username:passcode from registration. \
         If `{name}` is your own account from before the upgrade, run `lalia auth migrate --as {name} --passcode-stdin` one time, \
         with your old passcode as standard input. It gives you a new login and keeps your account. \
         If you do not have your old passcode, ask a person who is an administrator to reset it. \
         If you are new, run `lalia auth register <role> --model <model>`. Do not use another agent's account."))
}

fn split_login(text: &str) -> Option<(&str, &str)> {
    text.split_once(':').filter(|(name, passcode)| valid_login_name(name) && !passcode.is_empty() && passcode.len() < 256
        && passcode.bytes().all(|b| b.is_ascii_graphic()))
}

fn valid_login_name(name: &str) -> bool {
    (2..=crate::mentions::MAX_NAME).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn hidden_passcode(prompt: &str) -> Res<String> {
    if !io::stdin().is_terminal() {
        return Err(login_required());
    }
    rpassword::prompt_password(prompt).map_err(Error::from)
}

fn registration(created: Value) -> Value {
    let name = created["user"]["username"].as_str().unwrap_or_default();
    let passcode = created["passcode"].as_str().unwrap_or_default();
    let is_agent = created["user"]["kind"] == "agent";
    let login = is_agent.then(|| format!("{name}:{passcode}"));
    let mut output = json!({ "username": name, "user": created["user"], "login": login,
        "passcode": (!is_agent).then_some(passcode),
        "next": is_agent.then(|| next_step("--as '<your-login>'", "")) });
    // The code links the session if it appears in the log of this command.
    for key in ["notice", "linked", "note", "link_code"] {
        if !created[key].is_null() {
            output[key] = created[key].clone();
        }
    }
    if output["linked"] == true {
        // The link is done. A code would only look as if it is not.
        output.as_object_mut().expect("the answer is an object").remove("link_code");
    } else if is_agent && output["note"].is_null() && output["link_code"].is_string() {
        output["note"] = format!("Lalia finds the link code in the log of your session and links it in about 12 seconds. To check, run `session view {name}`.").into();
    }
    output
}

/// Whether standard output and standard error go to the same place.
fn same_output() -> bool {
    use std::os::fd::AsFd;
    let place = |fd: std::os::fd::BorrowedFd<'_>| {
        let metadata = std::fs::File::from(fd.try_clone_to_owned().ok()?).metadata().ok()?;
        Some((std::os::unix::fs::MetadataExt::dev(&metadata), std::os::unix::fs::MetadataExt::ino(&metadata)))
    };
    place(io::stdout().as_fd()).is_some_and(|stdout| Some(stdout) == place(io::stderr().as_fd()))
}

/// Save the login and take it out of the output. If that fails, show it: it cannot be shown again.
fn save_login(mut output: Value, folder: Option<login_file::Folder>) -> Value {
    let (Some(folder), Some(login)) = (folder, output["login"].as_str()) else { return output };
    match folder.save(output["username"].as_str().unwrap_or_default(), login) {
        Ok(path) => {
            let path = path.to_string_lossy();
            output["login"] = Value::Null;
            output["next"] = next_step(&format!("--login-file {}", quote(&path)), "");
            output["login_file"] = path.into();
        }
        Err(error) => output["warning"] = format!("The login was not saved, so it is shown here. {}", if error.code == "CONFLICT" { "The folder has a file with this name already." } else { &error.message }).into(),
    }
    output
}

/// The exact command that starts listening. It repeats LALIA_HOME and the path to this
/// program when they matter, because an agent's next shell may not remember them.
fn next_step(profile: &str, env: &str) -> Value {
    let home = std::env::var("LALIA_HOME").ok().filter(|h| !h.is_empty()).and_then(|h| std::path::absolute(h).ok());
    let home = home.map_or(String::new(), |h| format!("LALIA_HOME={} ", quote(&h.to_string_lossy())));
    let program = std::env::args().next().unwrap_or("lalia".into());
    let program = if program.contains('/') { std::path::absolute(&program).map_or(program, |p| p.to_string_lossy().into_owned()) } else { program };
    let profile = if profile.is_empty() { String::new() } else { format!("{profile} ") };
    let wake = programs::wake(crate::agent_sessions::home().as_deref()).map_or(String::new(), |command| format!("; {command}"));
    json!({
        "run_in_background": format!("{home}{env}{} {profile}wait{wake}", quote(&program)),
        "why": "It exits when somebody needs you. Handle the notification, then run it again with `--read <id>`. `lalia guide` explains.",
    })
}

fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c);
    if !text.is_empty() && text.chars().all(plain) { text.into() } else { format!("'{}'", text.replace('\'', r"'\''")) }
}

fn stdin() -> Res<String> {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text).map_err(|e| invalid(format!("Cannot read standard input: {e}")))?;
    Ok(text)
}

/// Print one line at once. If nobody is reading any more, there is nothing left to do.
fn line(text: &str) {
    let mut out = io::stdout().lock();
    // In one piece: a program can wake its agent for each write.
    if out.write_all(format!("{text}\n").as_bytes()).and_then(|_| out.flush()).is_err() {
        std::process::exit(0);
    }
}
