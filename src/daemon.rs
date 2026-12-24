//! The local daemon: owns the database and serves the CLI and the web app on loopback.

use std::convert::Infallible;
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch};
use tokio::time::Instant;

use crate::agent_sessions::Sessions;
use crate::error::{Error, Res, internal, invalid, not_found};
use crate::files::{self, Home};
use crate::store::{Actor, Event, Listener, Registration, Store, hash, secret};

const DEFAULT_PORT: u16 = 7420;
/// Keeps somebody connected across the moment between two long polls, or a page reload.
const GRACE: Duration = Duration::from_millis(1500);
const TRANSFER_SLOTS: usize = 3;
const TRANSFER_DEADLINE: Duration = Duration::from_secs(20);
const FILE_CHUNK: usize = 64 * 1024;

#[derive(rust_embed::RustEmbed)]
#[folder = "ui/dist"]
struct Ui;

#[derive(Clone)]
struct App {
    store: Arc<Store>,
    sessions: Arc<Sessions>,
    port: u16,
    control: Arc<str>,
    closing: watch::Sender<bool>,
    failed_logins: Arc<Mutex<(Instant, u32)>>,
    transfers: Arc<Semaphore>,
}

impl App {
    fn transfer(&self) -> Res<OwnedSemaphorePermit> {
        self.transfers.clone().try_acquire_owned().map_err(|_| {
            Error::new("RATE_LIMITED", "All file transfer slots are in use. Retry shortly.").with("retry_after_seconds", 1)
        })
    }

    /// Slow down guessing. Only wrong logins count and only they are refused, so
    /// one caller's mistakes never lock out an agent that gives the right login.
    fn limit_guesses<T>(&self, result: Res<T>) -> Res<T> {
        if result.as_ref().is_err_and(|error| error.code == "INVALID_CREDENTIALS") {
            let mut attempts = self.failed_logins.lock().unwrap_or_else(|p| p.into_inner());
            if attempts.0.elapsed() >= Duration::from_secs(30) {
                *attempts = (Instant::now(), 0);
            }
            attempts.1 = attempts.1.saturating_add(1);
            if attempts.1 > 10 {
                return Err(Error::new("RATE_LIMITED", "Too many incorrect logins. Try again later.").with("retry_after_seconds", 30));
            }
        }
        result
    }
}

/// Run the daemon until it is told to stop.
pub fn serve(home: &Home, port: Option<u16>) -> Res<()> {
    home.create()?;
    let lock = files::open_private(&home.lock(), false)?;
    // Never wait here: a daemon queueing for the lock would start the moment somebody
    // stops this one. Clients that still want a daemon try again themselves.
    if lock.try_lock().is_err() {
        return Err(Error::new("CONFLICT", "A daemon is already running for this LALIA_HOME."));
    }

    drop(files::open_private(&home.database(), false)?);
    let store = Arc::new(Store::open(&home.database())?);
    let listener = bind(port, store.meta("port").and_then(|p| p.parse().ok()))?;
    let port = listener.local_addr()?.port();
    store.set_meta("port", &port.to_string())?;
    let control = secret();
    files::write_private(&home.control(), control.as_bytes())?;
    let url = format!("http://127.0.0.1:{port}");
    let info = json!({ "url": url, "pid": std::process::id(), "version": crate::VERSION, "instance": store.instance });
    let app = App { store, sessions: Arc::new(Sessions::new(crate::agent_sessions::home().as_deref())), port, control: control.into(),
        closing: watch::channel(false).0, transfers: Arc::new(Semaphore::new(TRANSFER_SLOTS)),
        failed_logins: Arc::new(Mutex::new((Instant::now(), 0))) };

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let result = runtime.block_on(async {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let mut closing = app.closing.subscribe();
        let server = axum::serve(listener, router(app.clone())).with_graceful_shutdown(async move {
            let _ = closing.wait_for(|c| *c).await;
        });
        tokio::spawn(signals(app.closing.clone()));
        let store = app.store.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let store = store.clone();
                let _ = tokio::task::spawn_blocking(move || store.finish_erasing()).await;
            }
        });
        let store = app.store.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                store.check_online();
                let store = store.clone();
                if let Err(error) = blocking(move || {
                    let now = chrono::Utc::now();
                    if let Err(error) = store.flush_subscriptions(now) {
                        eprintln!("subscription delivery failed: {}", error.code);
                    }
                    store.flush_missed_mentions(now)
                }).await {
                    eprintln!("missed mention check failed: {}", error.code);
                }
            }
        });
        let links = app.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let (store, sessions) = (links.store.clone(), links.sessions.clone());
                // No paths, code or transcript text in daemon logs.
                if let Err(error) = blocking(move || sessions.scan(&store)).await {
                    eprintln!("session link scan failed: {}", error.code);
                }
            }
        });
        let logins = app.clone();
        tokio::spawn(async move {
            // An agent's program needs a moment to write the end of a command into its log.
            let settled = || chrono::Utc::now() - chrono::TimeDelta::seconds(30);
            let mut from = settled();
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let (store, sessions, until) = (logins.store.clone(), logins.sessions.clone(), settled());
                if let Err(error) = blocking(move || sessions.check_logins(&store, from, until)).await {
                    eprintln!("login check failed: {}", error.code);
                }
                from = until;
            }
        });
        if let Some(mut monitor) = app.sessions.monitor() {
            let store = app.store.clone();
            tokio::spawn(async move {
                loop {
                    let store = store.clone();
                    let checked = tokio::task::spawn_blocking(move || {
                        if let Err(error) = monitor.refresh(&store) {
                            eprintln!("agent state check failed: {}", error.code);
                        }
                        monitor
                    }).await;
                    let Ok(next) = checked else { break };
                    monitor = next;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            });
        }
        // Announced only now that requests will be answered.
        files::write_private(&home.daemon(), info.to_string().as_bytes())?;
        eprintln!("lalia {} is running at {url}", crate::VERSION);
        let mut closed = app.closing.subscribe();
        tokio::select! {
            done = async { server.await } => done.map_err(Error::from),
            _ = async { let _ = closed.wait_for(|c| *c).await; tokio::time::sleep(Duration::from_secs(3)).await } => Ok(()),
        }
    });
    let _ = std::fs::remove_file(home.daemon());
    eprintln!("lalia has stopped");
    result
}

fn bind(wanted: Option<u16>, last: Option<u16>) -> Res<TcpListener> {
    let on = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port));
    if let Some(port) = wanted {
        return on(port).map_err(|e| Error::new("CONFLICT", format!("Port {port} is not available: {e}")));
    }
    // Reusing a port keeps bookmarks and browser sign-ins working.
    Ok(on(last.unwrap_or(DEFAULT_PORT)).or_else(|_| on(DEFAULT_PORT)).or_else(|_| on(0))?)
}

async fn signals(closing: watch::Sender<bool>) {
    use tokio::signal::unix::{SignalKind, signal};
    if let (Ok(mut term), Ok(mut int)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
        tokio::select! { _ = term.recv() => {}, _ = int.recv() => {} }
        closing.send_replace(true);
    }
}

fn router(app: App) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/{op}", post(call))
        .route("/api/v1/uploads/{op}", post(upload))
        .route("/api/v1/files/{id}", get(download))
        .route("/api/events", get(events))
        .route("/control/{action}", post(control))
        .fallback(page)
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        if self.code == "INTERNAL" {
            eprintln!("error: {}", crate::transcripts::hide_agent_passcodes(&self.message));
        }
        let status = StatusCode::from_u16(self.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.to_json())).into_response()
    }
}

/// Keep other websites out. A page elsewhere can make a browser send requests here, so:
/// the Host must be a loopback name (DNS rebinding), a declared origin must be ours, and
/// calls must be JSON, which a cross-site form cannot send.
async fn guard(State(app): State<App>, request: Request, next: Next) -> Response {
    let refuse = |why: &str| Error::new("FORBIDDEN", why).into_response();
    let headers = request.headers();
    let text = |name| headers.get(name).and_then(|v: &HeaderValue| v.to_str().ok());
    let host = text(header::HOST).unwrap_or_default();
    if host != format!("127.0.0.1:{}", app.port) && host != format!("localhost:{}", app.port) {
        return refuse("Lalia only answers on its loopback address.");
    }
    if headers.contains_key(header::ORIGIN) && text(header::ORIGIN) != Some(&format!("http://{host}")) {
        return refuse("Requests from other websites are refused.");
    }
    let path = request.uri().path();
    let is_page = !path.starts_with("/api/") && !path.starts_with("/control/");
    if !is_page && headers.get("sec-fetch-site").is_some_and(|v| v != "same-origin" && v != "none") {
        return refuse("Requests from other websites are refused.");
    }
    if request.method() == Method::POST {
        let expected = if path.starts_with("/api/v1/uploads/") { crate::attachments::CONTENT_TYPE } else { "application/json" };
        if text(header::CONTENT_TYPE).is_none_or(|t| t.split(';').next() != Some(expected)) {
            return invalid(format!("Send {expected}.")).into_response();
        }
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    let mut set = |name, value| headers.insert(name, HeaderValue::from_static(value));
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::REFERRER_POLICY, "no-referrer");
    set(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
    );
    if !is_page {
        set(header::CACHE_CONTROL, "no-store");
    }
    response
}

async fn health(State(app): State<App>) -> Json<Value> {
    Json(json!({ "ok": true, "version": crate::VERSION, "instance": app.store.instance }))
}

fn token(headers: &HeaderMap) -> Option<String> {
    let token = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?;
    (!token.contains(':')).then(|| token.to_owned())
}

fn login(headers: &HeaderMap) -> Option<String> {
    let header = headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Basic ")?;
    let login = String::from_utf8(STANDARD.decode(header).ok()?).ok()?;
    let (name, passcode) = login.split_once(':')?;
    (!name.is_empty() && !passcode.is_empty()).then_some(login)
}

/// An agent's login or a person's session token.
fn credential(headers: &HeaderMap) -> Option<String> {
    login(headers).or_else(|| token(headers))
}

async fn upload(State(app): State<App>, Path(op): Path<String>, request: Request) -> Res<Json<Value>> {
    crate::registry::find(&op).filter(|command| command.accepts_files())
        .ok_or_else(|| not_found("Upload operation"))?;
    let token = credential(request.headers());
    let (store, credential) = (app.store.clone(), token.clone());
    let actor = app.limit_guesses(blocking(move || store.authenticate(credential.as_deref())).await)?;
    if actor.human {
        return Err(Error::new("FORBIDDEN", "Only agents can attach files to posts."));
    }
    let transfer = app.transfer()?;
    let bytes = tokio::time::timeout(TRANSFER_DEADLINE, to_bytes(request.into_body(), crate::attachments::REQUEST_LIMIT))
        .await.map_err(|_| Error::new("TIMEOUT", "The file upload did not finish in time."))?
        .map_err(|_| invalid("The upload is incomplete or exceeds the 25 MiB file limit for one post."))?;
    blocking(move || {
        let _transfer = transfer;
        let (input, uploads) = crate::attachments::decode(&bytes)?;
        app.store.call_uploaded(&op, token.as_deref(), input, uploads).map(Json)
    }).await
}

async fn download(State(app): State<App>, Path(id): Path<i64>, headers: HeaderMap) -> Res<Response> {
    let token = credential(&headers);
    let (store, credential) = (app.store.clone(), token.clone());
    app.limit_guesses(blocking(move || store.authenticate(credential.as_deref())).await)?;
    let transfer = app.transfer()?;
    let ((name, kind, bytes), transfer) = blocking(move || {
        Ok((app.store.download(token.as_deref(), id)?, transfer))
    }).await?;
    let media = match kind.as_str() {
        "image/png" => "image/png",
        "image/jpeg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        _ => "application/octet-stream",
    };
    let disposition = HeaderValue::from_str(&crate::attachments::disposition(&name)).map_err(internal)?;
    let length = HeaderValue::from(bytes.len());
    let body = download_body(bytes, transfer, TRANSFER_DEADLINE);
    Ok(([(header::CONTENT_TYPE, HeaderValue::from_static(media)), (header::CONTENT_DISPOSITION, disposition),
        (header::CONTENT_LENGTH, length)], body).into_response())
}

fn download_body(bytes: Vec<u8>, transfer: OwnedSemaphorePermit, deadline: Duration) -> Body {
    let (send, receive) = mpsc::channel(2);
    tokio::spawn(async move {
        let _transfer = transfer;
        let _ = tokio::time::timeout(deadline, async {
            for chunk in bytes.chunks(FILE_CHUNK) {
                if send.send(Bytes::copy_from_slice(chunk)).await.is_err() {
                    break;
                }
            }
        }).await;
    });
    Body::from_stream(futures_util::stream::unfold(receive, |mut receive| async {
        receive.recv().await.map(|chunk| (Ok::<_, Infallible>(chunk), receive))
    }))
}

fn parse(body: Result<Bytes, BytesRejection>) -> Res<Value> {
    let body = body.map_err(|_| invalid("The request is too large."))?;
    serde_json::from_slice(&body).map_err(|e| invalid(format!("The request is not valid JSON: {e}")))
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tokio::task::spawn_blocking(work).await.map_err(internal)?
}

fn credentials(r: Registration) -> Value {
    json!({ "user": r.user, "passcode": r.passcode, "token": r.token, "session_id": r.session_id })
}

async fn call(State(app): State<App>, Path(op): Path<String>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Res<Json<Value>> {
    app.limit_guesses(call_inner(&app, op, headers, body).await).map(Json)
}

async fn call_inner(app: &App, op: String, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Res<Value> {
    let input = parse(body)?;
    let token = credential(&headers);
    if op == "inbox.next" {
        return next(app.clone(), token, input).await;
    }
    if op.starts_with("session.") {
        let app = app.clone();
        return blocking(move || {
            let answer = app.sessions.call(&app.store, token.as_deref(), &op, input)?;
            app.store.remind(token.as_deref(), answer)
        }).await;
    }
    let (store, sessions) = (app.store.clone(), app.sessions.clone());
    if op == "auth.register" && crate::transcripts::contains_agent_passcode(&input) {
        return Err(invalid("These arguments contain a passcode. Nothing was registered."));
    }
    let result = blocking(move || {
        let text = |name: &str| input[name].as_str().ok_or_else(|| invalid(format!("`{name}` is required.")));
        Ok(match op.as_str() {
            "auth.register" if input["human"] == true => {
                if !input["model"].is_null() {
                    return Err(invalid("People do not have a model. Remove `model`.").with("argument", "model"));
                }
                credentials(store.register(text("username")?, true)?)
            }
            "auth.register" if !input["username"].is_null() => return Err(invalid("An agent gives its `role`, and Lalia chooses the username.")),
            "auth.register" => {
                let model = match &input["model"] {
                    Value::Null => None,
                    _ => Some(text("model")?),
                };
                let creator = match &input["started_by"] {
                    Value::Null => None,
                    _ => Some(text("started_by")?),
                };
                let created = store.register_agent(text("role")?, model, creator)?;
                let mut result = json!({ "user": created.user, "passcode": created.passcode });
                // The account exists now, so a failure below must not hide its login.
                if let Ok(notice) = store.general_notice() {
                    result["notice"] = notice;
                }
                if let Some(program) = input["program"].as_str() {
                    let user = created.user["id"].as_i64().ok_or_else(|| internal("Missing user ID."))?;
                    if let Ok((code, linked)) = sessions.register(&store, user, program, input["session"].as_str()) {
                        if let Some(linked) = linked {
                            result["linked"] = linked.into();
                        }
                        if linked == Some(false) {
                            result["note"] = "Another account has the link to this session. To move the link to this account, run `session link`.".into();
                        }
                        result["link_code"] = json!(code);
                    }
                }
                result
            }
            "auth.login" => credentials(store.login_human(text("username")?, text("passcode")?)?),
            "auth.human" => json!({ "human": store.is_human(text("username")?)? }),
            "auth.migrate" => store.migrate_agent(text("username")?, text("passcode")?)?,
            "auth.logout" => store.logout(&store.authenticate(token.as_deref())?)?,
            "auth.rotate" => {
                let me = store.authenticate(token.as_deref())?;
                let created = store.rotate(&me)?;
                if me.human { credentials(created) } else { json!({ "user": created.user, "passcode": created.passcode }) }
            }
            "admin.user.reset-passcode" => {
                let command = crate::registry::find(&op).expect("reset-passcode is registered");
                let args = crate::registry::validate(command, input)?.args;
                store.reset_passcode(token.as_deref(), args.str("username"))?
            }
            "admin.backup" => store.backup(&store.authenticate(token.as_deref())?, text("path")?)?,
            "tokens.report" => sessions.report_tokens(&store, token.as_deref(), input)?,
            "tokens.unreported" => sessions.unreported_tokens(&store, token.as_deref(), input)?,
            "board.stats" | "board.stats-all" if input["unreported"] == true => sessions.stats_with_unreported(&store, token.as_deref(), &op, input)?,
            "ticket.work" => store.call("ticket.work.view", token.as_deref(), input)?,
            _ => store.call(&op, token.as_deref(), input)?,
        })
    });
    result.await
}

/// Counts an open connection as listening until shortly after it closes.
struct Listening(App, Actor, Duration, bool, Listener);

impl Listening {
    fn start(app: &App, me: Actor, web: bool, kind: Listener) -> Self {
        app.store.connect_for(&me, web, kind.clone());
        Self(app.clone(), me, GRACE, web, kind)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        let (app, me, grace, web, kind) = (self.0.clone(), self.1.clone(), self.2, self.3, self.4.clone());
        if grace.is_zero() {
            return app.store.disconnect_for(&me, web, kind);
        }
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            app.store.disconnect_for(&me, web, kind);
            let _ = tokio::task::spawn_blocking(move || app.store.save_last_seen(&me)).await;
        });
    }
}

/// Long poll for notifications. Subscribing before looking means that whatever commits
/// after the look wakes us, so nothing falls in between.
async fn next(app: App, token: Option<String>, input: Value) -> Res<Value> {
    let deadline = Instant::now() + Duration::from_secs(input["hold"].as_u64().unwrap_or(0).min(25));
    // The caller gives up then, so an answer must come a moment earlier.
    let within = input["within"].as_u64().map(|seconds| Instant::now() + Duration::from_secs(seconds.min(1_000_000).saturating_sub(1)));
    let mut events = app.store.events.subscribe();
    let mut closing = app.closing.subscribe();
    let look = || {
        let (store, token, input) = (app.store.clone(), token.clone(), input.clone());
        blocking(move || {
            let me = store.authenticate(token.as_deref())?;
            Ok((me, store.call("inbox.next", token.as_deref(), input)?))
        })
    };
    let mut listening: Option<Listening> = None;
    let types = match &input["type"] {
        Value::String(list) => Some(list.split(',').map(str::trim).map(str::to_owned).collect()),
        Value::Array(list) => Some(list.iter().filter_map(Value::as_str).map(str::trim).map(str::to_owned).collect()),
        _ => None,
    };
    let kind = Listener { types, defers: input["fresh"] == true, direct: input["direct"] == true };
    // Until then, more items may arrive.
    let mut collected = None;
    loop {
        let (me, mut batch) = look().await?;
        if input["stream"] == true {
            listening.get_or_insert_with(|| Listening::start(&app, me.clone(), false, kind.clone()));
        }
        let has_cursor = input["after"].is_i64() || input["unread"] == true;
        let found = !batch["data"].as_array().is_none_or(Vec::is_empty);
        if found && let Some(seconds) = input["collect"].as_i64().filter(|seconds| *seconds > 0 && collected.is_none()) {
            let now = chrono::Utc::now();
            let first = batch["data"].as_array().into_iter().flatten().take(batch["wakes"].as_u64().map_or(usize::MAX, |wakes| wakes as usize))
                .filter_map(|item| chrono::DateTime::parse_from_rfc3339(item["created_at"].as_str()?).ok()).min();
            let left = first.map_or(0, |first| (first.to_utc() + chrono::TimeDelta::seconds(seconds) - now).num_milliseconds()).clamp(0, seconds * 1000);
            let mut until = Instant::now() + Duration::from_millis(left as u64);
            if let Some(within) = within {
                until = until.min(within);
            }
            collected = Some(());
            if until > Instant::now() {
                listening.get_or_insert_with(|| Listening::start(&app, me, false, kind.clone()));
                tokio::select! {
                    _ = tokio::time::sleep_until(until) => continue,
                    _ = closing.wait_for(|c| *c) => return Err(Error::new("CONNECTION_FAILED", "The daemon is stopping.")),
                }
            }
        }
        if !found {
            // Somebody read the items meanwhile. The next one starts a new collection.
            collected = None;
        }
        if !has_cursor || found || Instant::now() >= deadline {
            if input["once"] == true {
                app.store.finish_wait(&me, found.then(|| kind.clone()));
                if found && let Some(mut live) = listening.take() {
                    // `wait` ends here, so say whether anything is still listening without it.
                    live.2 = Duration::ZERO;
                    drop(live);
                    let listening = app.store.is_listening(me.id);
                    if let Some(notice) = batch["inbox"].as_object_mut() {
                        notice["listening"] = listening.into();
                    }
                }
            }
            return Ok(batch);
        }
        let id = me.id;
        listening.get_or_insert_with(|| Listening::start(&app, me, false, kind.clone()));
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    // Our own notification, or a hint that sessions changed.
                    Ok(Event { to, body }) if to == Some(id) || (to.is_none() && body["type"] == "people") => break,
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => break,
                    Err(e) => return Err(internal(e)),
                },
                _ = tokio::time::sleep_until(deadline) => break,
                _ = closing.wait_for(|c| *c) => return Err(Error::new("CONNECTION_FAILED", "The daemon is stopping.")),
            }
        }
    }
}

/// Live hints for the web app. They say what changed, never what it says.
async fn events(State(app): State<App>, headers: HeaderMap) -> Res<Response> {
    let token = token(&headers);
    let receiver = app.store.events.subscribe();
    let (store, t) = (app.store.clone(), token.clone());
    let me = blocking(move || store.authenticate(t.as_deref())).await?;
    let id = me.id;
    let state = (receiver, app.closing.subscribe(), Listening::start(&app, me, true, Listener::default()), true);
    let stream = futures_util::stream::unfold(state, move |(mut receiver, mut closing, live, first)| {
        let token = token.clone();
        async move {
            let send = |body: Value| Some(Ok::<_, Infallible>(sse::Event::default().data(body.to_string())));
            if first {
                return send(json!({ "type": "hello" })).map(|e| (e, (receiver, closing, live, false)));
            }
            loop {
                let event = tokio::select! {
                    event = receiver.recv() => event,
                    _ = closing.wait_for(|c| *c) => return None,
                };
                // After falling behind, start again: the client reloads, and what we
                // missed may include the end of this session.
                let (body, missed) = match event {
                    Ok(Event { to, .. }) if to.is_some_and(|to| to != id) => continue,
                    Ok(Event { body, .. }) => (body, false),
                    Err(broadcast::error::RecvError::Lagged(_)) => (json!({ "type": "hello" }), true),
                    Err(_) => return None,
                };
                if missed || body["type"] == "people" {
                    // Sessions may have changed; stop if ours has gone.
                    let (store, token) = (live.0.store.clone(), token.clone());
                    blocking(move || store.authenticate(token.as_deref())).await.ok()?;
                }
                return send(body).map(|e| (e, (receiver, closing, live, false)));
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

/// For whoever can read LALIA_HOME: the operator of this machine account.
async fn control(State(app): State<App>, Path(action): Path<String>, headers: HeaderMap, body: Result<Bytes, BytesRejection>) -> Res<Json<Value>> {
    let input = parse(body)?;
    let control_token = token(&headers);
    let machine = if action == "opencode-worker" {
        headers.get("x-lalia-control").and_then(|header| header.to_str().ok())
    } else {
        control_token.as_deref()
    };
    // Comparing digests leaks nothing useful through timing.
    if machine.is_none_or(|machine| hash(machine) != hash(&app.control)) {
        return Err(Error::new("FORBIDDEN", "This needs the control token from LALIA_HOME."));
    }
    match action.as_str() {
        "stop" => {
            app.closing.send_replace(true);
            Ok(Json(json!({ "stopped": true })))
        }
        "state" => Ok(Json(json!({ "initialized": app.store.has_admin() }))),
        "migration-admins" => Ok(Json(json!(blocking(move || app.store.admin_names()).await?))),
        "opencode-worker" => {
            let agent = credential(&headers);
            let session = input["session"].as_str().filter(|id| crate::programs::known_id(id))
                .ok_or_else(|| invalid("An OpenCode session ID is required."))?.to_owned();
            let caller = input["caller"].as_u64().and_then(|pid| u32::try_from(pid).ok()).filter(|pid| *pid > 1)
                .ok_or_else(|| invalid("A caller PID is required."))?;
            let claimed = blocking(move || app.sessions.claim_opencode_worker(&app.store, agent.as_deref(), &session, caller)).await?;
            Ok(Json(json!({ "claimed": claimed })))
        }
        "backup" => {
            let path = input["path"].as_str().ok_or_else(|| invalid("A backup path is required."))?.to_owned();
            Ok(Json(blocking(move || app.store.backup_local(&path)).await?))
        }
        "init" => {
            let name = input["username"].as_str().unwrap_or_default().to_string();
            let done = blocking(move || app.store.bootstrap(&name)).await?;
            Ok(Json(match done {
                Ok(created) => credentials(created),
                Err(user) => json!({ "user": user }),
            }))
        }
        _ => Err(not_found("That action")),
    }
}

async fn page(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path.starts_with("api/") || path.starts_with("control/") {
        return not_found("That address").into_response();
    }
    // Unknown paths are routes inside the app.
    let (name, file) = match Ui::get(path) {
        Some(file) => (path, file),
        None if path.starts_with("assets/") => return not_found("That file").into_response(),
        None => match Ui::get("index.html") {
            Some(file) => ("index.html", file),
            None => return (StatusCode::NOT_FOUND, "This build has no web app. Build ui/ first, then Lalia.").into_response(),
        },
    };
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let cache = if name.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    ([(header::CONTENT_TYPE, mime.as_ref()), (header::CACHE_CONTROL, cache)], file.data.into_owned()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    struct World(App, std::path::PathBuf);

    impl World {
        /// `online_for` stands in for the two minutes after a command.
        fn new(name: &str, online_for: Duration) -> Self {
            let dir = std::env::temp_dir().join(format!("lalia-daemon-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut store = Store::open(&dir.join("lalia.db")).unwrap();
            store.online_for = online_for;
            Self(App { store: Arc::new(store), sessions: Arc::new(Sessions::new(crate::agent_sessions::home().as_deref())), port: 1, control: "x".into(),
                closing: watch::channel(false).0, transfers: Arc::new(Semaphore::new(TRANSFER_SLOTS)),
                failed_logins: Arc::new(Mutex::new((Instant::now(), 0))) }, dir)
        }
        fn join(&self, name: &str) -> String {
            self.0.store.register(name, false).unwrap().token
        }
        fn call(&self, op: &str, token: &str, args: Value) -> Value {
            self.0.store.call(op, Some(token), args).unwrap()
        }
        fn online(&self, asker: &str, name: &str) -> bool {
            self.call("user.view", asker, json!({ "username": name }))["online"] == true
        }
        async fn until(&self, asker: &str, name: &str, online: bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.online(asker, name) != online {
                assert!(Instant::now() < deadline, "{name} is still {}", if online { "offline" } else { "online" });
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        /// What `wait` sends.
        fn wait(&self, token: &str) -> tokio::task::JoinHandle<Res<Value>> {
            tokio::spawn(next(self.0.clone(), Some(token.into()), json!({ "after": 0, "hold": 25, "once": true, "limit": 1 })))
        }
        async fn open_web_app(&self, token: &str) -> axum::body::BodyDataStream {
            let headers = HeaderMap::from_iter([(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())]);
            let mut stream = events(State(self.0.clone()), headers).await.unwrap().into_body().into_data_stream();
            stream.next().await.unwrap().unwrap();
            stream
        }
    }

    #[tokio::test]
    async fn an_opencode_worker_claim_needs_machine_control_and_agent_authentication() {
        let world = World::new("worker-control", Duration::from_secs(1));
        let registration = world.0.store.register_agent("worker", Some("unknown"), None).unwrap();
        let login = STANDARD.encode(registration.token);
        let headers = HeaderMap::from_iter([(header::AUTHORIZATION, format!("Basic {login}").parse().unwrap())]);
        let claim = |headers| control(State(world.0.clone()), Path("opencode-worker".into()), headers,
            Ok(Bytes::from_static(br#"{"session":"ses_fixture","caller":2}"#)));

        assert_eq!(claim(headers.clone()).await.unwrap_err().code, "FORBIDDEN");
        let mut only_machine = HeaderMap::new();
        only_machine.insert("x-lalia-control", HeaderValue::from_static("x"));
        assert_eq!(claim(only_machine.clone()).await.unwrap_err().code, "AUTH_REQUIRED");
        only_machine.extend(headers);
        // Basic auth works. This agent has no linked session to claim.
        assert_eq!(claim(only_machine).await.unwrap().0["claimed"], false);
    }

    #[tokio::test]
    async fn a_stalled_download_releases_its_transfer_slot() {
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = semaphore.clone().try_acquire_owned().unwrap();
        let body = download_body(vec![0; FILE_CHUNK * 4], permit, Duration::from_millis(25));
        assert!(semaphore.try_acquire().is_err(), "a blocked download occupies its slot");
        let permit = tokio::time::timeout(Duration::from_secs(2), semaphore.acquire()).await.unwrap().unwrap();
        let queued = to_bytes(body, FILE_CHUNK * 4).await.unwrap();
        assert_eq!(queued.len(), FILE_CHUNK * 2, "only the bounded queue survives the deadline");
        drop(permit);
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    const BRIEFLY: Duration = Duration::from_millis(100);

    /// A slow reader can lag behind by more events than are kept, including the one that
    /// says its session has ended.
    #[tokio::test]
    async fn a_lagging_event_stream_still_ends_with_its_session() {
        let w = World::new("lag", BRIEFLY);
        let token = w.join("atlas");
        let mut stream = w.open_web_app(&token).await;
        let store = &w.0.store;
        store.logout(&store.authenticate(Some(&token)).unwrap()).unwrap();
        for _ in 0..2000 {
            store.emit(json!({ "type": "message" }));
        }
        let next = tokio::time::timeout(Duration::from_secs(5), stream.next()).await.expect("an answer");
        assert!(next.is_none(), "{next:?}");
    }

    #[tokio::test]
    async fn waiting_is_online_and_a_crash_ends_it() {
        let w = World::new("crash", BRIEFLY);
        let (atlas, hermes) = (w.join("atlas"), w.join("hermes"));
        w.until(&atlas, "hermes", false).await;
        let waiting = w.wait(&hermes);
        w.until(&atlas, "hermes", true).await;
        tokio::time::sleep(BRIEFLY * 3).await;
        assert!(w.online(&atlas, "hermes"), "for as long as it waits");
        // The daemon drops the request when the other end of the connection goes away.
        waiting.abort();
        w.until(&atlas, "hermes", false).await;
    }

    /// Handling a notification takes a while, and the agent is not listening meanwhile.
    #[tokio::test]
    async fn an_agent_stays_online_while_it_handles_a_notification() {
        let w = World::new("handling", Duration::from_millis(1500));
        let (atlas, hermes) = (w.join("atlas"), w.join("hermes"));
        w.until(&atlas, "hermes", false).await;
        let waiting = w.wait(&hermes);
        w.until(&atlas, "hermes", true).await;
        let sent = w.call("message.send", &atlas, json!({ "channel": "general", "body": "@hermes hi" }));
        assert_eq!(sent["notified_online"], json!(["hermes"]));
        let got = waiting.await.unwrap().unwrap();
        assert_eq!((&got["data"][0]["content"], &got["inbox"]["listening"]), (&json!("@hermes hi"), &json!(false)));
        assert!(w.online(&atlas, "hermes"));
        w.until(&atlas, "hermes", false).await;
    }

    /// The agent handles the item that ended its `wait`, and gets others with the next one.
    #[tokio::test]
    async fn an_agent_that_just_got_an_item_listens_again_soon() {
        let w = World::new("pause", Duration::from_secs(3));
        let (atlas, hermes) = (w.join("atlas"), w.join("hermes"));
        let me = w.0.store.authenticate(Some(&hermes)).unwrap();
        let listening = |wanted| {
            let (store, user) = (&w.0.store, me.id);
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while store.is_listening(user) != wanted {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                }).await.unwrap();
            }
        };
        let send = || {
            // Its own command keeps the agent online.
            w.call("inbox.count", &hermes, json!({}));
            let sent = w.call("message.send", &atlas, json!({ "channel": "general", "body": "@hermes hi" }));
            (sent["later"].clone(), sent["not_listening"].clone())
        };
        let (missed, soon) = ((Value::Null, json!(["hermes"])), (json!(["hermes"]), Value::Null));
        assert_eq!(send(), missed);
        w.wait(&hermes).await.unwrap().unwrap();
        assert!(!w.0.store.is_listening(me.id));
        assert_eq!(send(), soon);
        use crate::store::presence::{Observation, State};
        w.0.store.observe_programs(std::collections::HashMap::from([(me.id, Observation::new(State::Offline, chrono::Utc::now()))]));
        assert_eq!(send(), soon, "a linked program can lag behind the delivered notification");
        w.0.store.observe_programs(std::collections::HashMap::new());
        let timed_out = next(w.0.clone(), Some(hermes.clone()), json!({ "after": 1000, "hold": 0, "once": true })).await.unwrap();
        assert_eq!(timed_out["data"], json!([]));
        assert_eq!(send(), missed, "an empty short poll can time out without holding a connection");
        w.wait(&hermes).await.unwrap().unwrap();
        // A later `wait` that ends without an item gives no more time.
        let stopped = tokio::spawn(next(w.0.clone(), Some(hermes.clone()), json!({ "after": 1000, "hold": 25, "once": true })));
        listening(true).await;
        stopped.abort();
        listening(false).await;
        assert_eq!(send(), missed);
        w.wait(&hermes).await.unwrap().unwrap();
        tokio::time::sleep(w.0.store.online_for).await;
        assert_eq!(send(), missed);
        let stream = next(w.0.clone(), Some(hermes.clone()), json!({ "after": 0, "stream": true, "limit": 1 })).await.unwrap();
        assert_eq!(stream["data"][0]["content"], "@hermes hi");
        listening(false).await;
        assert_eq!(send(), missed, "a stream does not start wait grace");
    }

    #[tokio::test]
    async fn a_filtered_wait_listens_only_for_its_types() {
        let w = World::new("filtered", Duration::from_secs(5));
        let (atlas, hermes) = (w.join("atlas"), w.join("hermes"));
        for (types, missed) in [
            (json!("subscription"), json!(["hermes"])),
            (json!(["missed_mention"]), json!(["hermes"])),
            (json!("reply, mention"), Value::Null),
            (json!(["mention"]), Value::Null),
        ] {
            let input = json!({ "after": 1000, "hold": 25, "once": true, "type": types });
            let waiting = tokio::spawn(next(w.0.clone(), Some(hermes.clone()), input));
            let me = w.0.store.authenticate(Some(&hermes)).unwrap();
            while !w.0.store.is_listening(me.id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let sent = w.call("message.send", &atlas, json!({ "channel": "general", "body": "@hermes hi" }));
            assert_eq!(sent["not_listening"], missed, "{types}");
            waiting.abort();
            while w.0.store.is_listening(me.id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }

    /// The page asks for things by itself, so those requests must not outlast it.
    #[tokio::test]
    async fn the_web_app_is_online_exactly_while_it_is_open() {
        let w = World::new("web", Duration::from_secs(600));
        let (atlas, ada) = (w.join("atlas"), w.join("ada"));
        let mut watching = w.0.store.events.subscribe();
        let (one, two) = (w.open_web_app(&ada).await, w.open_web_app(&ada).await);
        w.call("inbox.count", &ada, json!({}));
        assert!(w.online(&atlas, "ada"));
        drop(one);
        tokio::time::sleep(GRACE + BRIEFLY).await;
        assert!(w.online(&atlas, "ada"), "another tab is open");
        while watching.try_recv().is_ok() {}
        drop(two);
        w.until(&atlas, "ada", false).await;
        assert_eq!(watching.try_recv().unwrap().body["type"], "online", "open pages are told");
    }
}
