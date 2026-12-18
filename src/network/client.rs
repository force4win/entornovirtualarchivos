use crate::model::{
    APP_ID, DEFAULT_PORT, FilesResponseDto, HostStatusDto, PROTOCOL_VERSION, RemoteConnectionState,
    RemoteFileDto, TransferStatus,
};
use futures_util::StreamExt;
use reqwest::StatusCode;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum ClientEvent {
    RemoteState {
        generation: u64,
        state: RemoteConnectionState,
        files: Option<Vec<RemoteFileDto>>,
    },
    TransferProgress {
        task_id: Uuid,
        status: TransferStatus,
    },
}

/// Normalizes user input like `192.168.1.45` or `192.168.1.45:45891` into a base HTTP URL.
pub fn normalize_base_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Ingresa la IP de la otra máquina.".to_string());
    }
    let without_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);

    if without_scheme.contains('/') || without_scheme.contains('?') {
        return Err("Ingresa solo la IP (y opcionalmente :puerto).".to_string());
    }

    let host_port = if without_scheme.contains(':') {
        without_scheme.to_string()
    } else {
        format!("{without_scheme}:{DEFAULT_PORT}")
    };

    Ok(format!("http://{host_port}"))
}

pub fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| format!("No se pudo inicializar el cliente HTTP: {e}"))
}

/// Polls the remote host every 2.5 seconds until `cancel_token` is cancelled.
pub async fn run_remote_poller(
    generation: u64,
    base_url: String,
    cancel_token: CancellationToken,
    tx: Sender<ClientEvent>,
    repaint_cb: impl Fn() + Send + Sync + 'static,
) {
    let client = match build_http_client() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(ClientEvent::RemoteState {
                generation,
                state: RemoteConnectionState::Disconnected(e),
                files: None,
            });
            repaint_cb();
            return;
        }
    };

    let mut last_revision: Option<u64> = None;
    let mut consecutive_failures: u8 = 0;

    loop {
        if cancel_token.is_cancelled() {
            break;
        }

        let cycle_res = tokio::select! {
            _ = cancel_token.cancelled() => break,
            res = poll_once(&client, &base_url, last_revision) => res,
        };

        match cycle_res {
            Ok((status_dto, files_opt)) => {
                consecutive_failures = 0;
                if let Some(files_resp) = files_opt {
                    last_revision = Some(files_resp.revision);
                    let _ = tx.send(ClientEvent::RemoteState {
                        generation,
                        state: RemoteConnectionState::Connected(status_dto),
                        files: Some(files_resp.files),
                    });
                } else {
                    let _ = tx.send(ClientEvent::RemoteState {
                        generation,
                        state: RemoteConnectionState::Connected(status_dto),
                        files: None,
                    });
                }
                repaint_cb();
            }
            Err(err_msg) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                // Reset revision so the next reconnect refreshes the full list.
                if consecutive_failures >= 2 {
                    last_revision = None;
                    let _ = tx.send(ClientEvent::RemoteState {
                        generation,
                        state: RemoteConnectionState::Disconnected(err_msg),
                        files: None,
                    });
                    repaint_cb();
                }
            }
        }

        tokio::select! {
            _ = cancel_token.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_millis(2500)) => {}
        }
    }
}

async fn poll_once(
    client: &reqwest::Client,
    base_url: &str,
    last_revision: Option<u64>,
) -> Result<(HostStatusDto, Option<FilesResponseDto>), String> {
    let status_url = format!("{base_url}/api/v1/status");
    let status_resp = client
        .get(&status_url)
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .map_err(format_connect_error)?;

    if !status_resp.status().is_success() {
        return Err(format!(
            "El equipo respondió con estado HTTP {}.",
            status_resp.status()
        ));
    }

    let status_dto: HostStatusDto = status_resp
        .json()
        .await
        .map_err(|_| "El equipo destino no parece ejecutar esta aplicación.".to_string())?;

    if status_dto.app != APP_ID {
        return Err("La IP destino responde, pero no pertenece a esta aplicación.".to_string());
    }
    if status_dto.protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "Versión de protocolo incompatible (remota: {}, local: {}).",
            status_dto.protocol_version, PROTOCOL_VERSION
        ));
    }

    if !status_dto.sharing_active {
        return Ok((
            status_dto,
            Some(FilesResponseDto {
                revision: 0,
                files: Vec::new(),
            }),
        ));
    }

    let files_url = match last_revision {
        Some(rev) => format!("{base_url}/api/v1/files?since_rev={rev}"),
        None => format!("{base_url}/api/v1/files"),
    };

    let files_resp = client
        .get(&files_url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .map_err(format_connect_error)?;

    match files_resp.status() {
        StatusCode::NO_CONTENT => Ok((status_dto, None)),
        StatusCode::OK => {
            let dto: FilesResponseDto = files_resp
                .json()
                .await
                .map_err(|e| format!("Error leyendo lista de archivos: {e}"))?;
            Ok((status_dto, Some(dto)))
        }
        StatusCode::FORBIDDEN => Ok((
            status_dto,
            Some(FilesResponseDto {
                revision: 0,
                files: Vec::new(),
            }),
        )),
        other => Err(format!("Error consultando archivos (HTTP {other}).")),
    }
}

fn format_connect_error(err: reqwest::Error) -> String {
    if err.is_timeout() {
        "Tiempo de espera agotado. Verifica que la app esté abierta en la otra máquina y su firewall permita la conexión.".to_string()
    } else if err.is_connect() {
        "No se pudo conectar con la IP indicada (app cerrada, firewall bloqueando o distinto Wi-Fi).".to_string()
    } else {
        format!("Error de red: {err}")
    }
}

/// Streams a single file from the remote host into `destination` via a `.part` temporary file.
pub async fn download_remote_file(
    task_id: Uuid,
    base_url: String,
    file: RemoteFileDto,
    destination: PathBuf,
    cancel_token: CancellationToken,
    tx: Sender<ClientEvent>,
    repaint_cb: impl Fn() + Send + Sync + 'static,
) {
    let part_path = build_part_path(&destination);

    let result = stream_to_part(
        task_id,
        &base_url,
        &file,
        &part_path,
        &cancel_token,
        &tx,
        &repaint_cb,
    )
    .await;

    match result {
        Ok(total) => {
            if destination.exists() {
                let _ = tokio::fs::remove_file(&destination).await;
            }
            match tokio::fs::rename(&part_path, &destination).await {
                Ok(()) => {
                    let _ = tx.send(ClientEvent::TransferProgress {
                        task_id,
                        status: TransferStatus::Completed { total },
                    });
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    let _ = tx.send(ClientEvent::TransferProgress {
                        task_id,
                        status: TransferStatus::Failed(format!(
                            "No se pudo guardar el archivo final: {e}"
                        )),
                    });
                }
            }
        }
        Err(DownloadAbort::Cancelled) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tx.send(ClientEvent::TransferProgress {
                task_id,
                status: TransferStatus::Cancelled,
            });
        }
        Err(DownloadAbort::Failed(msg)) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tx.send(ClientEvent::TransferProgress {
                task_id,
                status: TransferStatus::Failed(msg),
            });
        }
    }

    repaint_cb();
}

enum DownloadAbort {
    Cancelled,
    Failed(String),
}

async fn stream_to_part(
    task_id: Uuid,
    base_url: &str,
    file: &RemoteFileDto,
    part_path: &PathBuf,
    cancel_token: &CancellationToken,
    tx: &Sender<ClientEvent>,
    repaint_cb: &(impl Fn() + Send + Sync),
) -> Result<u64, DownloadAbort> {
    let client = build_http_client().map_err(DownloadAbort::Failed)?;
    let url = format!("{base_url}/api/v1/files/{}/download", file.id);

    let resp = tokio::select! {
        _ = cancel_token.cancelled() => return Err(DownloadAbort::Cancelled),
        r = client.get(&url).send() => r.map_err(|e| DownloadAbort::Failed(format_connect_error(e)))?,
    };

    if !resp.status().is_success() {
        let status = resp.status();
        let body_msg = resp.text().await.unwrap_or_default();
        let msg = if body_msg.trim().is_empty() {
            format!("El host rechazó la descarga (HTTP {status}).")
        } else {
            body_msg
        };
        return Err(DownloadAbort::Failed(msg));
    }

    let expected_total = resp.content_length().unwrap_or(file.size);
    let out_file = tokio::fs::File::create(part_path)
        .await
        .map_err(|e| DownloadAbort::Failed(format!("No se pudo crear archivo destino: {e}")))?;
    let mut writer = tokio::io::BufWriter::with_capacity(64 * 1024, out_file);

    let mut stream = resp.bytes_stream();
    let mut received: u64 = 0;
    let started_at = Instant::now();
    let mut last_ui_emit = Instant::now() - Duration::from_secs(1);

    loop {
        let next_chunk = tokio::select! {
            _ = cancel_token.cancelled() => return Err(DownloadAbort::Cancelled),
            chunk = stream.next() => chunk,
        };

        match next_chunk {
            Some(Ok(bytes)) => {
                writer.write_all(&bytes).await.map_err(|e| {
                    DownloadAbort::Failed(format!("Error escribiendo en disco: {e}"))
                })?;
                received = received.saturating_add(bytes.len() as u64);

                if last_ui_emit.elapsed() >= Duration::from_millis(60) {
                    let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
                    let _ = tx.send(ClientEvent::TransferProgress {
                        task_id,
                        status: TransferStatus::Downloading {
                            received,
                            total: expected_total.max(received),
                            bytes_per_sec: received as f64 / elapsed,
                        },
                    });
                    repaint_cb();
                    last_ui_emit = Instant::now();
                }
            }
            Some(Err(e)) => {
                return Err(DownloadAbort::Failed(format!(
                    "Se interrumpió la transmisión desde el otro equipo: {e}"
                )));
            }
            None => break,
        }
    }

    writer
        .flush()
        .await
        .map_err(|e| DownloadAbort::Failed(format!("Error finalizando escritura: {e}")))?;

    if expected_total > 0 && received != expected_total {
        return Err(DownloadAbort::Failed(format!(
            "Descarga incompleta ({received} de {expected_total} bytes)."
        )));
    }

    Ok(received)
}

fn build_part_path(destination: &std::path::Path) -> PathBuf {
    let mut os = destination.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::{build_part_path, normalize_base_url};
    use std::path::Path;

    #[test]
    fn normalizes_ip_and_optional_port() {
        assert_eq!(
            normalize_base_url("192.168.1.25").unwrap(),
            "http://192.168.1.25:45890"
        );
        assert_eq!(
            normalize_base_url("http://192.168.1.25:50000/").unwrap(),
            "http://192.168.1.25:50000"
        );
        assert!(normalize_base_url("   ").is_err());
        assert!(normalize_base_url("192.168.1.25/ruta").is_err());
    }

    #[test]
    fn builds_part_path_safely() {
        let p = build_part_path(Path::new(r"C:\Temp\video.mp4"));
        assert_eq!(p, Path::new(r"C:\Temp\video.mp4.part"));
    }
}
