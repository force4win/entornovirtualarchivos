use crate::model::SharedHostRegistry;
use std::time::Duration;

/// Periodically verifies all referenced local files on disk and notifies the UI on changes.
pub async fn run_host_watcher(
    registry: SharedHostRegistry,
    repaint_cb: impl Fn() + Send + Sync + 'static,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(3));
    loop {
        interval.tick().await;
        let changed = {
            let mut guard = registry.write().expect("host registry lock poisoned");
            guard.refresh_from_disk()
        };
        if changed {
            repaint_cb();
        }
    }
}
