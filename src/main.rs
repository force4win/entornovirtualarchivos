#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod host_watcher;
mod model;
mod network;
mod ui;

use crate::host_watcher::run_host_watcher;
use crate::model::{DEFAULT_PORT, HostRegistry, default_board_path, detect_host_name};
use crate::network::server::start_host_server;
use crate::ui::VirtualDesktopApp;
use eframe::egui;
use std::sync::{Arc, RwLock};

fn main() -> eframe::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("No se pudo inicializar el runtime Tokio");

    let registry = Arc::new(RwLock::new(HostRegistry::new(
        detect_host_name(),
        default_board_path(),
    )));
    {
        let mut guard = registry.write().expect("registry lock");
        guard.load_persisted();
        guard.refresh_from_disk();
    }

    let (server_port, _server_handle) = rt
        .block_on(start_host_server(registry.clone(), DEFAULT_PORT))
        .expect("No se pudo iniciar el servidor local HTTP");

    let rt_handle = rt.handle().clone();
    let icon5 = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon5.png"))
        .expect("No se pudo cargar icon5.png");
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Entorno Virtual de Archivos")
            .with_icon(icon5)
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([820.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    let registry_for_ui = registry.clone();
    eframe::run_native(
        "Entorno Virtual de Archivos",
        native_options,
        Box::new(move |cc| {
            let repaint_ctx = cc.egui_ctx.clone();
            let watcher_registry = registry_for_ui.clone();
            rt_handle.spawn(async move {
                run_host_watcher(watcher_registry, move || {
                    repaint_ctx.request_repaint();
                })
                .await;
            });

            Ok(Box::new(VirtualDesktopApp::new(
                cc,
                rt_handle,
                registry_for_ui,
                server_port,
            )))
        }),
    )
}
