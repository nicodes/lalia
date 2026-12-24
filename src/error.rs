use serde_json::{Map, Value, json};

/// A failure as the caller sees it: a stable code, a sentence, and an exit status.
#[derive(Debug, Clone)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub extra: Map<String, Value>,
}

pub type Res<T> = Result<T, Error>;

/// Every error code: (code, HTTP status, exit status, worth retrying unchanged, meaning).
pub const CODES: &[(&str, u16, i32, bool, &str)] = &[
    ("INTERNAL", 500, 1, false, "Unexpected failure"),
    ("STORAGE_FULL", 500, 1, true, "The disk is full; nothing was written"),
    ("INVALID_INPUT", 400, 2, false, "The arguments are wrong; nothing was written"),
    ("AUTH_REQUIRED", 401, 3, false, "No identity was selected, or its session has ended"),
    ("INVALID_CREDENTIALS", 401, 3, false, "Unknown username or wrong passcode"),
    ("FORBIDDEN", 403, 4, false, "This identity may not do that"),
    ("ACCOUNT_SUSPENDED", 403, 4, false, "An administrator suspended this account"),
    ("NOT_FOUND", 404, 5, false, "No such item, or it is not yours to see"),
    ("NAME_TAKEN", 409, 6, false, "That name is already in use"),
    ("TICKET_ALREADY_CLAIMED", 409, 6, false, "The ticket already has an assignee"),
    ("IDEMPOTENCY_CONFLICT", 409, 6, false, "The key was already used with different input"),
    ("CONFLICT", 409, 6, false, "The item's current state does not allow this"),
    ("TIMEOUT", 408, 7, true, "Nothing arrived in time"),
    ("CONNECTION_FAILED", 503, 8, true, "The local daemon could not be reached"),
    ("RATE_LIMITED", 429, 9, true, "Too much too quickly; see retry_after_seconds"),
];

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        debug_assert!(CODES.iter().any(|c| c.0 == code), "undeclared error code {code}");
        Self { code, message: message.into(), extra: Map::new() }
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }

    fn row(&self) -> &'static (&'static str, u16, i32, bool, &'static str) {
        CODES.iter().find(|c| c.0 == self.code).unwrap_or(&CODES[0])
    }

    pub fn http_status(&self) -> u16 {
        self.row().1
    }

    pub fn exit(&self) -> i32 {
        self.row().2
    }

    pub fn to_json(&self) -> Value {
        let mut body = Map::new();
        body.insert("code".into(), json!(self.code));
        body.insert("message".into(), json!(crate::transcripts::hide_agent_passcodes(&self.message)));
        body.insert("retryable".into(), json!(self.row().3));
        body.extend(self.extra.iter().map(|(key, value)| (crate::transcripts::hide_agent_passcodes(key), redact_error_value(value))));
        json!({ "error": body })
    }

    /// Rebuild an error the daemon sent, so the CLI exits with the right status.
    pub fn from_json(value: &Value) -> Option<Self> {
        let body = value.get("error")?.as_object()?;
        let &(code, _, _, default_retryable, _) = CODES.iter().find(|c| Some(c.0) == body.get("code").and_then(Value::as_str))?;
        let mut extra = body.clone();
        for key in ["code", "message"] {
            extra.shift_remove(key);
        }
        if body.get("retryable").and_then(Value::as_bool).is_none_or(|value| value == default_retryable) {
            extra.shift_remove("retryable");
        }
        let message = body.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
        Some(Self { code, message, extra })
    }
}

fn redact_error_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::transcripts::hide_agent_passcodes(text)),
        Value::Array(values) => Value::Array(values.iter().map(redact_error_value).collect()),
        Value::Object(values) => Value::Object(values.iter().map(|(key, value)| {
            (crate::transcripts::hide_agent_passcodes(key), redact_error_value(value))
        }).collect()),
        value => value.clone(),
    }
}

/// For an agent from before the upgrade. It says nothing about the state of any account.
pub const MIGRATE: &str = "If you registered before logins had to be given with each command, run \
    `lalia auth migrate --as <username> --passcode-stdin` one time, with your old passcode as standard input. \
    It gives you a new login and keeps your account.";

pub fn invalid(message: impl Into<String>) -> Error {
    Error::new("INVALID_INPUT", message)
}

pub fn not_found(what: impl std::fmt::Display) -> Error {
    Error::new("NOT_FOUND", format!("{what} was not found."))
}

pub fn internal(cause: impl std::fmt::Display) -> Error {
    Error::new("INTERNAL", cause.to_string())
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DiskFull) => Error::new(
                "STORAGE_FULL",
                "The disk is full, so nothing was saved. Free some space and try again; Lalia never deletes inbox history to make room.",
            ),
            _ => internal(format!("database: {e}")),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        internal(e)
    }
}
