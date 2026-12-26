use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone)]
pub struct Error {
    pub status: u16,
    pub body: Value,
    /// Nothing was stored, and the same transaction may work when it runs again.
    pub again: bool,
}
impl Error {
    pub fn new(
        status: u16,
        code: &str,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            status,
            again: false,
            body: json!({"error":{"code":code,"message":message.into(),"hint":hint.into(),"retryable":status==429 || status==503}}),
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(
            400,
            "invalid_input",
            message,
            "Correct the request using the v1 contract and retry.",
        )
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(
            503,
            "dependency_unavailable",
            message,
            "Try again when the dependency is available. Obtain a fresh proof for app requests.",
        )
    }
    fn storage() -> Self {
        Self::new(
            503,
            "storage_unavailable",
            "Durable storage is unavailable.",
            "Retry later; do not assume a mutation succeeded.",
        )
    }
    /// Undoes the transaction and starts it over.
    pub fn again() -> Self {
        Self {
            again: true,
            ..Self::storage()
        }
    }
    pub fn not_found() -> Self {
        Self::new(
            404,
            "not_found",
            "The resource was not found.",
            "Check its ID and the signed-in account.",
        )
    }
    pub fn details(mut self, details: Value) -> Self {
        self.body["error"]["details"] = details;
        self
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.body["error"]["code"])
    }
}
impl std::error::Error for Error {}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        let code = e.as_database_error().and_then(|e| e.code());
        match code.as_deref() {
            // Another transaction was in the way: a serialization failure, a deadlock, or a row that
            // this one refers to was deleted meanwhile, such as a connection that ended.
            Some("40001" | "40P01" | "23503") => return Self::again(),
            // Postgres cannot store U+0000. Checked fields never contain it.
            Some("22021") => return Self::invalid("Text must not contain the character U+0000."),
            _ => {}
        }
        tracing::error!(error=%e,"database operation failed");
        if matches!(e, sqlx::Error::PoolTimedOut) {
            return Self::unavailable("The database is busy.");
        }
        Self::storage()
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::invalid("The request is not valid JSON for this operation.")
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(self.body),
        )
            .into_response()
    }
}
