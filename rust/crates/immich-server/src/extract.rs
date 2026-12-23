use axum::Json;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::error::ApiError;

pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => {
                let message = rejection.body_text();
                if rejection.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE {
                    Err(ApiError::BadRequest("Validation failed".to_string()))
                } else {
                    Err(ApiError::BadRequest(message))
                }
            }
        }
    }
}

pub struct EmptyResponse(pub StatusCode);

impl IntoResponse for EmptyResponse {
    fn into_response(self) -> Response {
        self.0.into_response()
    }
}
