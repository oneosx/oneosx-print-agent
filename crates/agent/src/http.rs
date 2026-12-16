//! Network-facing HTTP API under `/api/v1`.

use axum::http::{Method, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tower_http::cors::{AllowOrigin, CorsLayer};

pub fn router() -> Router {
    Router::new()
        .route("/api/v1/health", get(health).layer(health_cors()))
        .fallback(not_found)
}

#[derive(Debug, Serialize)]
pub struct Health {
    pub name: &'static str,
    pub version: &'static str,
    pub api: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        name: crate::SERVICE_NAME,
        version: crate::VERSION,
        api: "v1",
    })
}

/// Any page may read the health response: it lets the JS SDK find the agent
/// before the page's origin is authorized, and it holds nothing sensitive.
/// Every other endpoint is limited to authorized origins.
fn health_cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::mirror_request())
        .allow_methods([Method::GET])
        .allow_private_network(true)
}

#[derive(Debug, Serialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Serialize)]
pub struct ErrorDetail {
    pub code: &'static str,
    pub message: &'static str,
}

async fn not_found() -> (StatusCode, Json<ErrorBody>) {
    (
        StatusCode::NOT_FOUND,
        Json(ErrorBody {
            error: ErrorDetail {
                code: "not_found",
                message: "no such endpoint",
            },
        }),
    )
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    async fn send(request: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = router().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn health_identifies_service() {
        let request = Request::get("/api/v1/health").body(Body::empty()).unwrap();
        let (status, _, body) = send(request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({ "name": "oneosx-print-agent", "version": crate::VERSION, "api": "v1" })
        );
    }

    #[tokio::test]
    async fn health_is_readable_cross_origin_without_wildcard() {
        let request = Request::get("/api/v1/health")
            .header(header::ORIGIN, "https://domain.com")
            .body(Body::empty())
            .unwrap();
        let (_, headers, _) = send(request).await;
        assert_eq!(
            headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
            "https://domain.com"
        );
    }

    #[tokio::test]
    async fn health_preflight_allows_private_network() {
        let request = Request::builder()
            .method(Method::OPTIONS)
            .uri("/api/v1/health")
            .header(header::ORIGIN, "https://domain.com")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
            .header("access-control-request-private-network", "true")
            .body(Body::empty())
            .unwrap();
        let response = router().oneshot(request).await.unwrap();
        assert!(response.status().is_success());
        assert_eq!(
            response.headers()["access-control-allow-private-network"],
            "true"
        );
    }

    #[tokio::test]
    async fn unknown_path_returns_error_code() {
        let request = Request::get("/api/v1/nope").body(Body::empty()).unwrap();
        let (status, headers, body) = send(request).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
        assert_eq!(body["error"]["code"], "not_found");
    }
}
