use crate::model::SharedHostRegistry;
use axum::body::Body;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use std::convert::Infallible;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

struct MaybeConnectInfo(Option<SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeConnectInfo {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0),
        ))
    }
}

#[derive(Debug, Deserialize)]
pub struct FilesQuery {
    pub since_rev: Option<u64>,
}

pub fn build_router(registry: SharedHostRegistry) -> Router {
    Router::new()
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/files", get(get_files))
        .route("/api/v1/files/{id}/download", get(download_file))
        .with_state(registry)
}

/// Starts the read-only host HTTP server, falling back to an ephemeral port if `preferred_port` is busy.
pub async fn start_host_server(
    registry: SharedHostRegistry,
    preferred_port: u16,
) -> Result<(u16, tokio::task::JoinHandle<()>), String> {
    let listener = match TcpListener::bind(("0.0.0.0", preferred_port)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("0.0.0.0", 0))
            .await
            .map_err(|e| format!("No se pudo iniciar el servidor local: {e}"))?,
    };

    let bound_port = listener
        .local_addr()
        .map_err(|e| format!("No se pudo leer el puerto local: {e}"))?
        .port();

    let app = build_router(registry);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    Ok((bound_port, handle))
}

async fn get_status(State(registry): State<SharedHostRegistry>) -> impl IntoResponse {
    let guard = registry.read().expect("host registry lock poisoned");
    Json(guard.status_dto())
}

async fn get_files(
    State(registry): State<SharedHostRegistry>,
    Query(query): Query<FilesQuery>,
) -> Response {
    let guard = registry.read().expect("host registry lock poisoned");
    if !guard.sharing_active {
        return (
            StatusCode::FORBIDDEN,
            "El equipo remoto pausó temporalmente el uso compartido.",
        )
            .into_response();
    }
    if query.since_rev == Some(guard.revision) {
        return StatusCode::NO_CONTENT.into_response();
    }
    Json(guard.files_dto()).into_response()
}

async fn download_file(
    State(registry): State<SharedHostRegistry>,
    Path(id): Path<Uuid>,
    MaybeConnectInfo(remote_addr): MaybeConnectInfo,
) -> Response {
    let record = {
        let guard = registry.read().expect("host registry lock poisoned");
        if !guard.sharing_active {
            return (
                StatusCode::FORBIDDEN,
                "El equipo remoto pausó temporalmente el uso compartido.",
            )
                .into_response();
        }
        guard.find_file(id)
    };

    let Some(record) = record else {
        return (StatusCode::NOT_FOUND, "Archivo no encontrado.").into_response();
    };

    let meta = match tokio::fs::metadata(&record.path).await {
        Ok(m) if m.is_file() => m,
        _ => {
            return (
                StatusCode::NOT_FOUND,
                "El archivo ya no está disponible en el disco del host.",
            )
                .into_response();
        }
    };

    let file = match tokio::fs::File::open(&record.path).await {
        Ok(f) => f,
        Err(_) => {
            return (
                StatusCode::LOCKED,
                "El archivo está bloqueado o en uso por otro programa en el host.",
            )
                .into_response();
        }
    };

    if let Some(addr) = remote_addr {
        let mut guard = registry.write().expect("host registry lock poisoned");
        guard.last_downloader_ip = Some(addr.ip().to_string());
    }

    let size = meta.len();
    let stream = ReaderStream::with_capacity(file, 64 * 1024);
    let body = Body::from_stream(stream);

    let safe_name = record.name.replace(['"', '\r', '\n', '\\'], "_");
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::OK;

    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(len_val) = HeaderValue::from_str(&size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_val);
    }
    if let Ok(disp_val) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, disp_val);
    }

    response
}

#[cfg(test)]
mod tests {
    use super::build_router;
    use crate::model::{FilesResponseDto, HostRegistry, HostStatusDto};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use std::sync::{Arc, RwLock};
    use tower::ServiceExt;
    use uuid::Uuid;

    #[tokio::test]
    async fn serves_status_files_and_streams_download() {
        let temp_dir = std::env::temp_dir().join(format!("eva_srv_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let file_path = temp_dir.join("saludo.txt");
        std::fs::write(&file_path, b"Hola desde entorno virtual").unwrap();

        let registry = Arc::new(RwLock::new(HostRegistry::new("PC-TEST".to_string(), None)));
        let added = {
            let mut guard = registry.write().unwrap();
            guard.add_file(file_path.clone(), [20.0, 30.0]).unwrap()
        };

        let app = build_router(registry.clone());

        // 1. Check status
        let status_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(status_res.status(), StatusCode::OK);
        let status_bytes = status_res.into_body().collect().await.unwrap().to_bytes();
        let status_dto: HostStatusDto = serde_json::from_slice(&status_bytes).unwrap();
        assert_eq!(status_dto.host_name, "PC-TEST");

        // 2. Check files list
        let files_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/files")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(files_res.status(), StatusCode::OK);
        let files_bytes = files_res.into_body().collect().await.unwrap().to_bytes();
        let files_dto: FilesResponseDto = serde_json::from_slice(&files_bytes).unwrap();
        assert_eq!(files_dto.files.len(), 1);
        assert_eq!(files_dto.files[0].id, added.id);

        // 3. Check 204 when since_rev matches
        let unchanged_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/files?since_rev={}", files_dto.revision))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unchanged_res.status(), StatusCode::NO_CONTENT);

        // 4. Stream download
        let dl_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/files/{}/download", added.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(dl_res.status(), StatusCode::OK);
        let dl_bytes = dl_res.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&dl_bytes[..], b"Hola desde entorno virtual");

        // 5. Paused sharing returns 403
        registry.write().unwrap().set_sharing_active(false);
        let paused_res = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/files")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(paused_res.status(), StatusCode::FORBIDDEN);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
