use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    Validation(Vec<Value>),
    Internal(String),
}

impl ApiError {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) | Self::Conflict(_) | Self::Validation(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::Unauthorized(message)
            | Self::Forbidden(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Internal(message) => message,
            Self::Validation(_) => "Validation failed",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        if status == StatusCode::INTERNAL_SERVER_ERROR {
            tracing::error!("{}", self.message());
        }
        let body = match &self {
            Self::Validation(errors) => json!({ "message": "Validation failed", "errors": errors }),
            _ => json!({ "message": self.message() }),
        };
        (status, axum::Json(body)).into_response()
    }
}

impl From<turso::Error> for ApiError {
    fn from(value: turso::Error) -> Self {
        Self::Internal(format!("Database error: {value}"))
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, serde::Serialize)]
pub struct BodyMessage {
    pub message: Value,
}
