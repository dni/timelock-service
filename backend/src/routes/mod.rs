use axum::extract::{FromRequest, Request};
use axum::routing::get;
use axum::{Json, Router};
use serde::de::DeserializeOwned;
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::AppState;
use crate::error::ApiError;

mod admin;
mod bond;
mod bonds;
mod webhook;

pub fn router(state: AppState) -> Router {
    let static_dir = state.settings.static_dir.clone();
    let mut app = Router::new()
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .nest("/api/v1/bonds", bonds::router())
        .nest("/api/v1/bond", bond::router())
        .nest("/api/v1/admin", admin::router(state.clone()))
        .nest("/api/v1/webhook", webhook::router())
        .with_state(state);

    // The SPA: real files when they exist, index.html for client-side routes.
    if static_dir.is_dir() {
        let index = static_dir.join("index.html");
        app = app.fallback_service(ServeDir::new(&static_dir).fallback(ServeFile::new(index)));
    }

    app.layer(CorsLayer::very_permissive())
        .layer(TraceLayer::new_for_http())
}

/// `Json` whose rejections come back as `{"detail": ...}` with status 422.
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
            Err(rejection) => Err(ApiError::unprocessable(rejection.body_text())),
        }
    }
}

/// Constant-time string comparison for secrets.
pub(crate) fn secret_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
