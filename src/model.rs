use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const DEFAULT_PORT: u16 = 45890;
pub const PROTOCOL_VERSION: u32 = 1;
pub const APP_ID: &str = "entorno-virtual-archivos";

/// Local reference stored by the host. Never exposes `path` over the network.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostFileRecord {
    pub id: Uuid,
    pub path: PathBuf,
    pub name: String,
    pub extension: String,
    pub size: u64,
    pub modified_unix: u64,
    pub available: bool,
    pub pos: [f32; 2],
}

/// Public representation of a file sent over HTTP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteFileDto {
    pub id: Uuid,
    pub name: String,
    pub extension: String,
    pub size: u64,
    pub modified_unix: u64,
    pub available: bool,
    pub pos: [f32; 2],
}

impl From<&HostFileRecord> for RemoteFileDto {
    fn from(value: &HostFileRecord) -> Self {
        Self {
            id: value.id,
            name: value.name.clone(),
            extension: value.extension.clone(),
            size: value.size,
            modified_unix: value.modified_unix,
            available: value.available,
            pos: value.pos,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostStatusDto {
    pub app: String,
    pub protocol_version: u32,
    pub host_name: String,
    pub sharing_active: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesResponseDto {
    pub revision: u64,
    pub files: Vec<RemoteFileDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedBoard {
    pub files: Vec<PersistedFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedFileEntry {
    pub id: Uuid,
    pub path: PathBuf,
    pub pos: [f32; 2],
}

/// Shared host registry holding only local file references.
#[derive(Debug)]
pub struct HostRegistry {
    pub host_name: String,
    pub sharing_active: bool,
    pub revision: u64,
    pub files: Vec<HostFileRecord>,
    pub last_downloader_ip: Option<String>,
    pub persistence_path: Option<PathBuf>,
}

pub type SharedHostRegistry = Arc<RwLock<HostRegistry>>;

impl HostRegistry {
    pub fn new(host_name: String, persistence_path: Option<PathBuf>) -> Self {
        Self {
            host_name,
            sharing_active: true,
            revision: 1,
            files: Vec::new(),
            last_downloader_ip: None,
            persistence_path,
        }
    }

    pub fn load_persisted(&mut self) {
        let Some(path) = &self.persistence_path else {
            return;
        };
        let Ok(content) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(board) = serde_json::from_str::<PersistedBoard>(&content) else {
            return;
        };

        for entry in board.files {
            if self.files.iter().any(|f| f.id == entry.id) {
                continue;
            }
            let record = build_record_from_existing_id(entry.id, entry.path, entry.pos);
            self.files.push(record);
        }
        self.revision = self.revision.saturating_add(1);
    }

    pub fn save_persisted(&self) {
        let Some(path) = &self.persistence_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let board = PersistedBoard {
            files: self
                .files
                .iter()
                .map(|f| PersistedFileEntry {
                    id: f.id,
                    path: f.path.clone(),
                    pos: f.pos,
                })
                .collect(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&board) {
            let _ = std::fs::write(path, json);
        }
    }

    /// Adds a local file reference. Folders are rejected explicitly.
    pub fn add_file(&mut self, path: PathBuf, pos: [f32; 2]) -> Result<HostFileRecord, String> {
        let meta = std::fs::metadata(&path)
            .map_err(|e| format!("No se pudo leer '{}': {e}", path.display()))?;

        if meta.is_dir() {
            return Err("Solo se permiten archivos individuales, no carpetas.".to_string());
        }
        if !meta.is_file() {
            return Err("El elemento seleccionado no es un archivo regular válido.".to_string());
        }

        let canonical = std::fs::canonicalize(&path).unwrap_or(path);
        if self.files.iter().any(|f| f.path == canonical) {
            return Err("Este archivo ya está agregado en tu escritorio virtual.".to_string());
        }

        let record = build_record_from_meta(Uuid::new_v4(), canonical, &meta, pos);
        self.files.push(record.clone());
        self.revision = self.revision.saturating_add(1);
        self.save_persisted();
        Ok(record)
    }

    pub fn remove_file(&mut self, id: Uuid) -> bool {
        let prev_len = self.files.len();
        self.files.retain(|f| f.id != id);
        if self.files.len() != prev_len {
            self.revision = self.revision.saturating_add(1);
            self.save_persisted();
            true
        } else {
            false
        }
    }

    pub fn move_file(&mut self, id: Uuid, pos: [f32; 2]) {
        if let Some(file) = self.files.iter_mut().find(|f| f.id == id) {
            let moved = (file.pos[0] - pos[0]).abs() > 0.5 || (file.pos[1] - pos[1]).abs() > 0.5;
            if moved {
                file.pos = [pos[0].max(8.0), pos[1].max(8.0)];
                self.revision = self.revision.saturating_add(1);
                self.save_persisted();
            }
        }
    }

    pub fn set_sharing_active(&mut self, active: bool) {
        if self.sharing_active != active {
            self.sharing_active = active;
            self.revision = self.revision.saturating_add(1);
        }
    }

    /// Verifies each local file reference on disk and bumps `revision` if anything changed.
    pub fn refresh_from_disk(&mut self) -> bool {
        let mut changed = false;
        for file in &mut self.files {
            match std::fs::metadata(&file.path) {
                Ok(meta) if meta.is_file() => {
                    let size = meta.len();
                    let modified_unix = extract_modified_unix(&meta);
                    if !file.available || file.size != size || file.modified_unix != modified_unix {
                        file.available = true;
                        file.size = size;
                        file.modified_unix = modified_unix;
                        changed = true;
                    }
                }
                _ => {
                    if file.available {
                        file.available = false;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.revision = self.revision.saturating_add(1);
        }
        changed
    }

    pub fn status_dto(&self) -> HostStatusDto {
        HostStatusDto {
            app: APP_ID.to_string(),
            protocol_version: PROTOCOL_VERSION,
            host_name: self.host_name.clone(),
            sharing_active: self.sharing_active,
            revision: self.revision,
        }
    }

    pub fn files_dto(&self) -> FilesResponseDto {
        FilesResponseDto {
            revision: self.revision,
            files: self.files.iter().map(RemoteFileDto::from).collect(),
        }
    }

    pub fn find_file(&self, id: Uuid) -> Option<HostFileRecord> {
        self.files.iter().find(|f| f.id == id).cloned()
    }
}

fn build_record_from_existing_id(id: Uuid, path: PathBuf, pos: [f32; 2]) -> HostFileRecord {
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => build_record_from_meta(id, path, &meta, pos),
        _ => {
            let (name, extension) = extract_name_ext(&path);
            HostFileRecord {
                id,
                path,
                name,
                extension,
                size: 0,
                modified_unix: 0,
                available: false,
                pos,
            }
        }
    }
}

fn build_record_from_meta(
    id: Uuid,
    path: PathBuf,
    meta: &std::fs::Metadata,
    pos: [f32; 2],
) -> HostFileRecord {
    let (name, extension) = extract_name_ext(&path);
    HostFileRecord {
        id,
        path,
        name,
        extension,
        size: meta.len(),
        modified_unix: extract_modified_unix(meta),
        available: true,
        pos,
    }
}

fn extract_name_ext(path: &Path) -> (String, String) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "archivo".to_string());
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    (name, extension)
}

fn extract_modified_unix(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct NetworkAdapterInfo {
    pub name: String,
    pub description: String,
    pub ip: String,
    pub is_wifi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallStatus {
    Checking,
    Configured,
    Missing,
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum RemoteConnectionState {
    Idle,
    Connecting,
    Connected(HostStatusDto),
    Disconnected(String),
}

#[derive(Debug, Clone)]
pub enum TransferStatus {
    Connecting,
    Downloading {
        received: u64,
        total: u64,
        bytes_per_sec: f64,
    },
    Completed {
        total: u64,
    },
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct TransferTask {
    pub id: Uuid,
    pub file_name: String,
    pub destination: PathBuf,
    pub status: TransferStatus,
    pub cancel_token: CancellationToken,
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn default_board_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("EntornoVirtualArchivos").join("board.json"))
}

pub fn detect_host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "Mi-Equipo".to_string())
}

#[cfg(test)]
mod tests {
    use super::HostRegistry;
    use uuid::Uuid;

    #[test]
    fn rejects_directories_and_tracks_deleted_files() {
        let temp_dir = std::env::temp_dir().join(format!("eva_model_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let file_path = temp_dir.join("doc.txt");
        std::fs::write(&file_path, b"contenido").unwrap();

        let mut reg = HostRegistry::new("PC".to_string(), None);
        assert!(reg.add_file(temp_dir.clone(), [10.0, 10.0]).is_err());

        let added = reg.add_file(file_path.clone(), [20.0, 30.0]).unwrap();
        assert!(added.available);
        assert_eq!(added.size, 9);

        // Removing the file from disk marks reference as unavailable during refresh
        std::fs::remove_file(&file_path).unwrap();
        assert!(reg.refresh_from_disk());
        assert!(!reg.files[0].available);

        assert!(reg.remove_file(added.id));
        assert!(reg.files.is_empty());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
