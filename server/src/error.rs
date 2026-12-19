use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::i18n::{t, t_vars};

#[derive(Debug, Clone)]
pub struct AppError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

pub type ApiResult<T> = Result<T, AppError>;

impl AppError {
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "BAD_REQUEST", message)
    }

    pub fn validation(message: impl Into<String>, details: Option<Value>) -> Self {
        let mut e = Self::new(StatusCode::BAD_REQUEST, "VALIDATION", message);
        e.details = details;
        e
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", message)
    }

    pub fn unauthorized_default() -> Self {
        Self::unauthorized(t("err.unauthorized"))
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", message)
    }

    pub fn forbidden_default() -> Self {
        Self::forbidden(t("err.forbidden"))
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", message)
    }

    pub fn not_found_default() -> Self {
        Self::not_found(t("err.notFound"))
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, "CONFLICT", message)
    }

    pub fn payment_required(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::PAYMENT_REQUIRED,
            "INSUFFICIENT_BALANCE",
            message,
        )
    }

    pub fn payment_required_default() -> Self {
        Self::payment_required(t("err.insufficientBalance"))
    }

    pub fn rate_limited() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            t("err.tooManyRequests"),
        )
    }

    pub fn pve(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self::new(
            StatusCode::BAD_GATEWAY,
            "PVE_ERROR",
            t_vars("err.pve", &[("message", &msg)]),
        )
    }

    pub fn internal(message: impl std::fmt::Display) -> Self {
        tracing::error!(scope = "HTTP", error = %message, "请求处理异常");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            t("err.internal"),
        )
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AppError {}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "error": self.code,
            "message": self.message,
        });
        if let Some(details) = self.details {
            body["details"] = details;
        }
        (self.status, Json(body)).into_response()
    }
}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        match &err {
            sqlx::Error::RowNotFound => Self::new(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                t("err.recordNotFound"),
            ),
            sqlx::Error::Database(db_err) => {
                let code = db_err.code().unwrap_or_default();
                let msg = db_err.message();
                if code == "23505"
                    || code == "2067"
                    || code == "1555"
                    || msg.contains("UNIQUE constraint failed")
                {
                    return Self::new(StatusCode::CONFLICT, "CONFLICT", t("err.duplicate"));
                }
                if code == "23503"
                    || code == "787"
                    || msg.contains("FOREIGN KEY constraint failed")
                {
                    return Self::new(StatusCode::CONFLICT, "CONFLICT", t("err.relationExists"));
                }
                Self::internal(err.to_string())
            }
            _ => Self::internal(err.to_string()),
        }
    }
}

impl From<anyhow::Error> for AppError {
    fn from(err: anyhow::Error) -> Self {
        if let Some(app) = err.downcast_ref::<AppError>() {
            return app.clone();
        }
        Self::internal(err.to_string())
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::bad_request(err.to_string())
    }
}
