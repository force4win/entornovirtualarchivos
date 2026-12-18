use crate::model::{
    FirewallStatus, NetworkAdapterInfo, RemoteConnectionState, RemoteFileDto, SharedHostRegistry,
    TransferStatus, TransferTask, format_bytes,
};
use crate::network::client::{
    ClientEvent, download_remote_file, normalize_base_url, run_remote_poller,
};
use crate::network::firewall::{
    apply_firewall_rule_elevated, check_firewall_status, display_firewall_command,
};
use crate::network::wifi_ip::detect_local_adapters;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Frame, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Vec2,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    LocalHost,
    RemotePeer,
}

#[derive(Debug, Clone)]
pub enum UiBackgroundEvent {
    FirewallChecked(FirewallStatus),
    FirewallApplied(Result<(), String>),
}

pub struct VirtualDesktopApp {
    rt: tokio::runtime::Handle,
    host_registry: SharedHostRegistry,
    server_port: u16,

    adapters: Vec<NetworkAdapterInfo>,
    selected_adapter_idx: usize,

    firewall_status: FirewallStatus,
    show_firewall_modal: bool,
    firewall_include_public: bool,
    firewall_busy: bool,
    firewall_feedback: Option<String>,

    mode: ViewMode,
    remote_ip_input: String,
    active_remote_base_url: Option<String>,
    poller_generation: u64,
    poller_cancel: Option<CancellationToken>,
    remote_state: RemoteConnectionState,
    remote_files: Vec<RemoteFileDto>,

    transfers: Vec<TransferTask>,
    dragging_local_id: Option<Uuid>,
    notice_banner: Option<(String, bool)>, // (message, is_error)

    client_tx: Sender<ClientEvent>,
    client_rx: Receiver<ClientEvent>,
    bg_tx: Sender<UiBackgroundEvent>,
    bg_rx: Receiver<UiBackgroundEvent>,
}

impl VirtualDesktopApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        rt: tokio::runtime::Handle,
        host_registry: SharedHostRegistry,
        server_port: u16,
    ) -> Self {
        configure_visuals(&cc.egui_ctx);

        let (client_tx, client_rx) = channel();
        let (bg_tx, bg_rx) = channel();
        let adapters = detect_local_adapters();

        let app = Self {
            rt,
            host_registry,
            server_port,
            adapters,
            selected_adapter_idx: 0,
            firewall_status: FirewallStatus::Checking,
            show_firewall_modal: false,
            firewall_include_public: false,
            firewall_busy: false,
            firewall_feedback: None,
            mode: ViewMode::LocalHost,
            remote_ip_input: String::new(),
            active_remote_base_url: None,
            poller_generation: 0,
            poller_cancel: None,
            remote_state: RemoteConnectionState::Idle,
            remote_files: Vec::new(),
            transfers: Vec::new(),
            dragging_local_id: None,
            notice_banner: None,
            client_tx,
            client_rx,
            bg_tx,
            bg_rx,
        };

        app.trigger_firewall_check(cc.egui_ctx.clone());
        app
    }

    fn trigger_firewall_check(&self, ctx: egui::Context) {
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let status = check_firewall_status();
            let _ = tx.send(UiBackgroundEvent::FirewallChecked(status));
            ctx.request_repaint();
        });
    }

    fn trigger_firewall_apply(&mut self, ctx: egui::Context) {
        self.firewall_busy = true;
        self.firewall_feedback = None;
        let port = self.server_port;
        let include_public = self.firewall_include_public;
        let tx = self.bg_tx.clone();
        std::thread::spawn(move || {
            let res = apply_firewall_rule_elevated(port, include_public);
            let _ = tx.send(UiBackgroundEvent::FirewallApplied(res));
            ctx.request_repaint();
        });
    }

    fn current_local_ip(&self) -> Option<&str> {
        self.adapters
            .get(self.selected_adapter_idx)
            .map(|a| a.ip.as_str())
    }

    fn connect_to_remote(&mut self, ctx: &egui::Context) {
        let base_url = match normalize_base_url(&self.remote_ip_input) {
            Ok(url) => url,
            Err(msg) => {
                self.notice_banner = Some((msg, true));
                return;
            }
        };

        self.disconnect_remote();
        self.poller_generation = self.poller_generation.saturating_add(1);
        let generation = self.poller_generation;
        let cancel = CancellationToken::new();
        self.poller_cancel = Some(cancel.clone());
        self.active_remote_base_url = Some(base_url.clone());
        self.remote_state = RemoteConnectionState::Connecting;
        self.remote_files.clear();
        self.notice_banner = None;

        let tx = self.client_tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            run_remote_poller(generation, base_url, cancel, tx, move || {
                repaint_ctx.request_repaint();
            })
            .await;
        });
    }

    fn disconnect_remote(&mut self) {
        if let Some(cancel) = self.poller_cancel.take() {
            cancel.cancel();
        }
        self.active_remote_base_url = None;
        self.remote_state = RemoteConnectionState::Idle;
        self.remote_files.clear();
    }

    fn start_bring_file(&mut self, file: RemoteFileDto, ctx: &egui::Context) {
        let Some(base_url) = self.active_remote_base_url.clone() else {
            self.notice_banner = Some(("No hay una conexión activa al equipo remoto.".into(), true));
            return;
        };

        let Some(destination) = rfd::FileDialog::new()
            .set_title("Guardar archivo traído en...")
            .set_file_name(&file.name)
            .save_file()
        else {
            return;
        };

        let task_id = Uuid::new_v4();
        let cancel_token = CancellationToken::new();
        self.transfers.push(TransferTask {
            id: task_id,
            file_name: file.name.clone(),
            destination: destination.clone(),
            status: TransferStatus::Connecting,
            cancel_token: cancel_token.clone(),
        });

        let tx = self.client_tx.clone();
        let repaint_ctx = ctx.clone();
        self.rt.spawn(async move {
            download_remote_file(
                task_id,
                base_url,
                file,
                destination,
                cancel_token,
                tx,
                move || {
                    repaint_ctx.request_repaint();
                },
            )
            .await;
        });
    }

    fn add_local_paths(&mut self, paths: Vec<PathBuf>, drop_origin: Option<Pos2>) {
        let mut added_count = 0usize;
        let mut last_error: Option<String> = None;

        let existing_len = {
            let guard = self.host_registry.read().expect("registry lock");
            guard.files.len()
        };

        for (idx, path) in paths.into_iter().enumerate() {
            let pos = match drop_origin {
                Some(p) => [
                    (p.x - 56.0 + (idx as f32 * 26.0)).max(16.0),
                    (p.y - 44.0 + (idx as f32 * 26.0)).max(16.0),
                ],
                None => grid_slot(existing_len + idx),
            };
            let mut guard = self.host_registry.write().expect("registry lock");
            match guard.add_file(path, pos) {
                Ok(_) => added_count += 1,
                Err(e) => last_error = Some(e),
            }
        }

        if let Some(err) = last_error {
            self.notice_banner = Some((err, true));
        } else if added_count > 0 {
            let msg = if added_count == 1 {
                "Archivo referenciado en tu escritorio virtual.".to_string()
            } else {
                format!("{added_count} archivos referenciados en tu escritorio virtual.")
            };
            self.notice_banner = Some((msg, false));
        }
    }

    fn drain_background_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.client_rx.try_recv() {
            match ev {
                ClientEvent::RemoteState {
                    generation,
                    state,
                    files,
                } => {
                    if generation == self.poller_generation {
                        self.remote_state = state;
                        if let Some(list) = files {
                            self.remote_files = list;
                        }
                    }
                }
                ClientEvent::TransferProgress { task_id, status } => {
                    if let Some(task) = self.transfers.iter_mut().find(|t| t.id == task_id) {
                        task.status = status;
                    }
                }
            }
        }

        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                UiBackgroundEvent::FirewallChecked(status) => {
                    self.firewall_status = status;
                }
                UiBackgroundEvent::FirewallApplied(res) => {
                    self.firewall_busy = false;
                    match res {
                        Ok(()) => {
                            self.firewall_feedback =
                                Some("Regla de Firewall aplicada correctamente.".to_string());
                            self.firewall_status = FirewallStatus::Checking;
                            self.trigger_firewall_check(ctx.clone());
                        }
                        Err(err) => {
                            self.firewall_feedback = Some(err);
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for VirtualDesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_background_events(&ctx);

        self.render_top_bar(ui, &ctx);

        if !self.transfers.is_empty() {
            self.render_transfers_panel(ui);
        }

        self.render_desktop_canvas(ui, &ctx);

        if self.show_firewall_modal {
            self.render_firewall_modal(&ctx);
        }
    }
}

impl VirtualDesktopApp {
    fn render_top_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::Panel::top("top_bar")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(20, 24, 33))
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(42, 49, 66))),
            )
            .show(ui, |ui| {
                // Row 1: Local Wi-Fi IP, sharing toggle, Firewall indicator
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Entorno Virtual")
                            .strong()
                            .size(16.0)
                            .color(Color32::from_rgb(235, 241, 255)),
                    );
                    ui.separator();

                    if self.adapters.is_empty() {
                        ui.label(
                            RichText::new("Sin adaptador Wi-Fi/Ethernet activo")
                                .color(Color32::from_rgb(255, 165, 90)),
                        );
                    } else {
                        let current = &self.adapters[self.selected_adapter_idx];
                        let label_kind = if current.is_wifi { "Wi-Fi" } else { "Red" };
                        ui.label(
                            RichText::new(format!("Tu IP ({label_kind}):"))
                                .color(Color32::from_rgb(165, 178, 204)),
                        );

                        let ip_badge = format!("{}:{}", current.ip, self.server_port);
                        if ui
                            .button(
                                RichText::new(format!("{}  (Copiar IP)", current.ip))
                                    .strong()
                                    .color(Color32::from_rgb(110, 220, 170)),
                            )
                            .on_hover_text(format!("Adaptador: {}\nPuerto activo: {ip_badge}\nClic para copiar solo la IP", current.description))
                            .clicked()
                        {
                            ctx.copy_text(current.ip.clone());
                            self.notice_banner = Some((
                                format!("IP copiada al portapapeles: {}", current.ip),
                                false,
                            ));
                        }

                        if self.adapters.len() > 1 {
                            egui::ComboBox::from_id_salt("adapter_picker")
                                .selected_text(&current.name)
                                .show_ui(ui, |ui| {
                                    for (idx, ad) in self.adapters.iter().enumerate() {
                                        let kind = if ad.is_wifi { "Wi-Fi" } else { "ETH" };
                                        ui.selectable_value(
                                            &mut self.selected_adapter_idx,
                                            idx,
                                            format!("[{kind}] {} - {}", ad.name, ad.ip),
                                        );
                                    }
                                });
                        }
                    }

                    if ui
                        .small_button("Actualizar red")
                        .on_hover_text("Volver a detectar IPs del Wi-Fi")
                        .clicked()
                    {
                        self.adapters = detect_local_adapters();
                        self.selected_adapter_idx = 0;
                    }

                    ui.separator();

                    // Sharing toggle
                    let mut sharing = {
                        self.host_registry
                            .read()
                            .expect("registry lock")
                            .sharing_active
                    };
                    let toggle_text = if sharing {
                        "Compartiendo: Activo"
                    } else {
                        "Compartiendo: Pausado"
                    };
                    let toggle_color = if sharing {
                        Color32::from_rgb(46, 130, 88)
                    } else {
                        Color32::from_rgb(110, 82, 42)
                    };
                    if ui
                        .add(egui::Button::new(RichText::new(toggle_text).color(Color32::WHITE)).fill(toggle_color))
                        .clicked()
                    {
                        sharing = !sharing;
                        self.host_registry
                            .write()
                            .expect("registry lock")
                            .set_sharing_active(sharing);
                    }

                    ui.separator();

                    // Firewall badge
                    let (fw_label, fw_fill) = match &self.firewall_status {
                        FirewallStatus::Checking => (
                            "Firewall: comprobando...".to_string(),
                            Color32::from_rgb(56, 64, 84),
                        ),
                        FirewallStatus::Configured => (
                            "Firewall: OK".to_string(),
                            Color32::from_rgb(42, 112, 76),
                        ),
                        FirewallStatus::Missing => (
                            "Firewall: sin regla (Configurar)".to_string(),
                            Color32::from_rgb(176, 108, 28),
                        ),
                        FirewallStatus::Error(_) => (
                            "Firewall: revisar".to_string(),
                            Color32::from_rgb(156, 52, 52),
                        ),
                    };
                    if ui
                        .add(egui::Button::new(RichText::new(fw_label).color(Color32::WHITE)).fill(fw_fill))
                        .on_hover_text("Abrir guía y configuración del Firewall de Windows")
                        .clicked()
                    {
                        self.show_firewall_modal = true;
                        self.firewall_feedback = None;
                    }
                });

                ui.add_space(6.0);

                // Row 2: Mode tabs + Remote IP connector
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(
                            self.mode == ViewMode::LocalHost,
                            RichText::new("  Mi Escritorio (Compartir)  ").strong(),
                        )
                        .clicked()
                    {
                        self.mode = ViewMode::LocalHost;
                    }

                    if ui
                        .selectable_label(
                            self.mode == ViewMode::RemotePeer,
                            RichText::new("  Explorar otra IP (Traer)  ").strong(),
                        )
                        .clicked()
                    {
                        self.mode = ViewMode::RemotePeer;
                    }

                    ui.separator();

                    ui.label("IP remota:");
                    let input_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.remote_ip_input)
                            .desired_width(160.0)
                            .hint_text("Ej: 192.168.1.50"),
                    );
                    let enter_pressed = input_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    if ui.button("Conectar").clicked() || enter_pressed {
                        self.mode = ViewMode::RemotePeer;
                        self.connect_to_remote(ctx);
                    }

                    if self.active_remote_base_url.is_some() && ui.button("Desconectar").clicked() {
                        self.disconnect_remote();
                    }

                    match &self.remote_state {
                        RemoteConnectionState::Idle => {}
                        RemoteConnectionState::Connecting => {
                            ui.label(
                                RichText::new("Conectando...")
                                    .color(Color32::from_rgb(245, 200, 95)),
                            );
                        }
                        RemoteConnectionState::Connected(status) => {
                            let badge = if status.sharing_active {
                                format!("Conectado a {}", status.host_name)
                            } else {
                                format!("Conectado a {} (pausado)", status.host_name)
                            };
                            ui.label(
                                RichText::new(badge)
                                    .strong()
                                    .color(Color32::from_rgb(110, 225, 165)),
                            );
                        }
                        RemoteConnectionState::Disconnected(err) => {
                            ui.label(
                                RichText::new("Desconectado")
                                    .strong()
                                    .color(Color32::from_rgb(245, 110, 110)),
                            )
                            .on_hover_text(err);
                        }
                    }
                });
            });
    }

    fn render_desktop_canvas(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(15, 19, 27))
                    .inner_margin(Margin::same(12)),
            )
            .show(ui, |ui| {
                // Notice banner
                if let Some((msg, is_err)) = self.notice_banner.clone() {
                    let (bg, fg) = if is_err {
                        (Color32::from_rgb(84, 34, 38), Color32::from_rgb(255, 205, 205))
                    } else {
                        (Color32::from_rgb(28, 66, 52), Color32::from_rgb(198, 248, 224))
                    };
                    Frame::new()
                        .fill(bg)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(msg).color(fg));
                                if ui.small_button("Cerrar").clicked() {
                                    self.notice_banner = None;
                                }
                            });
                        });
                    ui.add_space(8.0);
                }

                // Handle OS drag & drop
                let dropped: Vec<PathBuf> = ctx.input(|i| {
                    i.raw
                        .dropped_files
                        .iter()
                        .map(|f| f.path().to_path_buf())
                        .collect()
                });
                if !dropped.is_empty() {
                    match self.mode {
                        ViewMode::LocalHost => {
                            let pointer = ctx.input(|i| i.pointer.hover_pos());
                            self.add_local_paths(dropped, pointer);
                        }
                        ViewMode::RemotePeer => {
                            self.notice_banner = Some((
                                "El escritorio remoto es de solo lectura. Cambia a 'Mi Escritorio' para agregar tus archivos.".to_string(),
                                true,
                            ));
                        }
                    }
                }

                match self.mode {
                    ViewMode::LocalHost => self.render_local_host_view(ui),
                    ViewMode::RemotePeer => self.render_remote_peer_view(ui, ctx),
                }
            });
    }

    fn render_local_host_view(&mut self, ui: &mut egui::Ui) {
        let (files, last_ip) = {
            let guard = self.host_registry.read().expect("registry lock");
            (guard.files.clone(), guard.last_downloader_ip.clone())
        };

        ui.horizontal_wrapped(|ui| {
            if ui.button("+ Agregar archivo...").clicked()
                && let Some(picked) = rfd::FileDialog::new()
                    .set_title("Seleccionar archivos para referenciar")
                    .pick_files()
            {
                self.add_local_paths(picked, None);
            }

            ui.label(
                RichText::new(
                    "Arrastra archivos aquí para referenciarlos (solo archivos individuales, sin carpetas).",
                )
                .color(Color32::from_rgb(145, 158, 184)),
            );

            if let Some(ip) = last_ip {
                ui.separator();
                ui.label(
                    RichText::new(format!("Última descarga solicitada por: {ip}"))
                        .color(Color32::from_rgb(140, 200, 255)),
                );
            }
        });

        ui.add_space(8.0);

        let avail = ui.available_size();
        let canvas_size = Vec2::new(avail.x.max(400.0), avail.y.max(260.0));
        let (canvas_rect, _) = ui.allocate_exact_size(canvas_size, Sense::hover());

        paint_desktop_grid(ui.painter(), canvas_rect, false);

        if files.is_empty() {
            let share_ip = self.current_local_ip().unwrap_or("tu IP Wi-Fi");
            ui.painter().text(
                canvas_rect.center(),
                Align2::CENTER_CENTER,
                format!(
                    "Tu escritorio virtual está vacío.\nArrastra archivos aquí o pulsa '+ Agregar archivo...'.\nOtros en tu mismo Wi-Fi pueden conectarse a: {share_ip}"
                ),
                FontId::proportional(15.0),
                Color32::from_rgb(130, 142, 168),
            );
            return;
        }

        for file in files {
            let card_pos = Pos2::new(
                (canvas_rect.min.x + file.pos[0]).clamp(
                    canvas_rect.min.x + 8.0,
                    (canvas_rect.max.x - 130.0).max(canvas_rect.min.x + 8.0),
                ),
                (canvas_rect.min.y + file.pos[1]).clamp(
                    canvas_rect.min.y + 8.0,
                    (canvas_rect.max.y - 118.0).max(canvas_rect.min.y + 8.0),
                ),
            );
            let card_rect = Rect::from_min_size(card_pos, Vec2::new(122.0, 110.0));
            let resp = ui.interact(
                card_rect,
                ui.make_persistent_id(("local_card", file.id)),
                Sense::click_and_drag(),
            );

            if resp.drag_started() {
                self.dragging_local_id = Some(file.id);
            }
            if resp.dragged() && self.dragging_local_id == Some(file.id) {
                let delta = resp.drag_delta();
                let new_rel = [file.pos[0] + delta.x, file.pos[1] + delta.y];
                self.host_registry
                    .write()
                    .expect("registry lock")
                    .move_file(file.id, new_rel);
            }
            if resp.drag_stopped() && self.dragging_local_id == Some(file.id) {
                self.dragging_local_id = None;
            }

            draw_desktop_file_card(
                ui.painter(),
                card_rect,
                &file.name,
                &file.extension,
                file.size,
                file.available,
                resp.hovered(),
            );

            let hover_text = if file.available {
                format!("Ruta local: {}\nTamaño: {}", file.path.display(), format_bytes(file.size))
            } else {
                format!(
                    "ARCHIVO NO ENCONTRADO EN DISCO\nÚltima ruta: {}",
                    file.path.display()
                )
            };
            resp.clone().on_hover_text(hover_text);

            resp.context_menu(|ui| {
                ui.label(RichText::new(&file.name).strong());
                ui.separator();
                if ui.button("Copiar ruta en disco").clicked() {
                    ui.ctx().copy_text(file.path.display().to_string());
                    ui.close();
                }
                if ui
                    .button(RichText::new("Quitar del escritorio virtual").color(Color32::from_rgb(255, 145, 145)))
                    .clicked()
                {
                    self.host_registry
                        .write()
                        .expect("registry lock")
                        .remove_file(file.id);
                    ui.close();
                }
            });
        }
    }

    fn render_remote_peer_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Modo solo lectura: haz clic derecho sobre un archivo → 'Traer a mi equipo...'")
                    .color(Color32::from_rgb(150, 175, 210)),
            );
        });
        ui.add_space(8.0);

        let avail = ui.available_size();
        let canvas_size = Vec2::new(avail.x.max(400.0), avail.y.max(260.0));
        let (canvas_rect, _) = ui.allocate_exact_size(canvas_size, Sense::hover());

        paint_desktop_grid(ui.painter(), canvas_rect, true);

        match &self.remote_state {
            RemoteConnectionState::Idle => {
                ui.painter().text(
                    canvas_rect.center(),
                    Align2::CENTER_CENTER,
                    "Ingresa arriba la IP de otro equipo en tu Wi-Fi y pulsa 'Conectar'\npara ver los archivos compartidos en su escritorio virtual.",
                    FontId::proportional(15.0),
                    Color32::from_rgb(130, 142, 168),
                );
                return;
            }
            RemoteConnectionState::Connecting => {
                ui.painter().text(
                    canvas_rect.center(),
                    Align2::CENTER_CENTER,
                    "Conectando con el equipo remoto...",
                    FontId::proportional(15.0),
                    Color32::from_rgb(245, 200, 95),
                );
                return;
            }
            RemoteConnectionState::Disconnected(reason) => {
                ui.painter().text(
                    canvas_rect.center(),
                    Align2::CENTER_CENTER,
                    format!(
                        "No hay conexión con el equipo remoto.\n{reason}\n\nReintenta automáticamente cada pocos segundos mientras la app siga abierta."
                    ),
                    FontId::proportional(14.0),
                    Color32::from_rgb(240, 130, 130),
                );
                return;
            }
            RemoteConnectionState::Connected(status) => {
                if !status.sharing_active {
                    ui.painter().text(
                        canvas_rect.center(),
                        Align2::CENTER_CENTER,
                        format!(
                            "{} pausó temporalmente el uso compartido de su escritorio.",
                            status.host_name
                        ),
                        FontId::proportional(15.0),
                        Color32::from_rgb(235, 190, 110),
                    );
                    return;
                }
                if self.remote_files.is_empty() {
                    ui.painter().text(
                        canvas_rect.center(),
                        Align2::CENTER_CENTER,
                        format!(
                            "Conectado a {}, pero aún no ha agregado archivos a su escritorio virtual.",
                            status.host_name
                        ),
                        FontId::proportional(15.0),
                        Color32::from_rgb(140, 154, 180),
                    );
                    return;
                }
            }
        }

        let files_snapshot = self.remote_files.clone();
        let mut file_to_bring: Option<RemoteFileDto> = None;

        for file in files_snapshot {
            let card_pos = Pos2::new(
                (canvas_rect.min.x + file.pos[0]).clamp(
                    canvas_rect.min.x + 8.0,
                    (canvas_rect.max.x - 130.0).max(canvas_rect.min.x + 8.0),
                ),
                (canvas_rect.min.y + file.pos[1]).clamp(
                    canvas_rect.min.y + 8.0,
                    (canvas_rect.max.y - 118.0).max(canvas_rect.min.y + 8.0),
                ),
            );
            let card_rect = Rect::from_min_size(card_pos, Vec2::new(122.0, 110.0));
            let resp = ui.interact(
                card_rect,
                ui.make_persistent_id(("remote_card", file.id)),
                Sense::click(),
            );

            draw_desktop_file_card(
                ui.painter(),
                card_rect,
                &file.name,
                &file.extension,
                file.size,
                file.available,
                resp.hovered(),
            );

            let hover = if file.available {
                format!(
                    "{}\nTamaño: {}\nClic derecho → 'Traer a mi equipo...'",
                    file.name,
                    format_bytes(file.size)
                )
            } else {
                format!("{} (No disponible actualmente en el disco del host)", file.name)
            };
            resp.clone().on_hover_text(hover);

            if resp.double_clicked() && file.available {
                file_to_bring = Some(file.clone());
            }

            resp.context_menu(|ui| {
                ui.label(RichText::new(&file.name).strong());
                ui.label(
                    RichText::new(format_bytes(file.size))
                        .small()
                        .color(Color32::from_rgb(160, 170, 190)),
                );
                ui.separator();
                if ui
                    .add_enabled(file.available, egui::Button::new("Traer a mi equipo..."))
                    .clicked()
                {
                    file_to_bring = Some(file.clone());
                    ui.close();
                }
            });
        }

        if let Some(f) = file_to_bring {
            self.start_bring_file(f, ctx);
        }
    }

    fn render_transfers_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("transfers_panel")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(22, 27, 37))
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(45, 54, 74))),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Transferencias hacia tu equipo").strong());
                    if ui.small_button("Limpiar finalizadas").clicked() {
                        self.transfers.retain(|t| {
                            matches!(
                                t.status,
                                TransferStatus::Connecting | TransferStatus::Downloading { .. }
                            )
                        });
                    }
                });
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .max_height(130.0)
                    .show(ui, |ui| {
                        let mut remove_ids = Vec::new();
                        for task in &self.transfers {
                            ui.horizontal(|ui| {
                                ui.set_min_height(24.0);
                                ui.label(RichText::new(&task.file_name).strong());

                                match &task.status {
                                    TransferStatus::Connecting => {
                                        ui.add(
                                            egui::ProgressBar::new(0.0)
                                                .desired_width(240.0)
                                                .text("Conectando..."),
                                        );
                                        if ui.small_button("Cancelar").clicked() {
                                            task.cancel_token.cancel();
                                        }
                                    }
                                    TransferStatus::Downloading {
                                        received,
                                        total,
                                        bytes_per_sec,
                                    } => {
                                        let frac = if *total > 0 {
                                            (*received as f32 / *total as f32).clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        };
                                        let label = format!(
                                            "{} / {}  ({}/s)",
                                            format_bytes(*received),
                                            format_bytes(*total),
                                            format_bytes(*bytes_per_sec as u64)
                                        );
                                        ui.add(
                                            egui::ProgressBar::new(frac)
                                                .desired_width(280.0)
                                                .show_percentage()
                                                .text(label),
                                        );
                                        if ui.small_button("Cancelar").clicked() {
                                            task.cancel_token.cancel();
                                        }
                                    }
                                    TransferStatus::Completed { total } => {
                                        ui.add(
                                            egui::ProgressBar::new(1.0)
                                                .desired_width(220.0)
                                                .fill(Color32::from_rgb(46, 130, 88))
                                                .text(format!("Completado ({})", format_bytes(*total))),
                                        );
                                        if ui.small_button("Mostrar en carpeta").clicked() {
                                            reveal_in_explorer(&task.destination);
                                        }
                                        if ui.small_button("Quitar").clicked() {
                                            remove_ids.push(task.id);
                                        }
                                    }
                                    TransferStatus::Cancelled => {
                                        ui.label(
                                            RichText::new("Cancelada")
                                                .color(Color32::from_rgb(230, 185, 95)),
                                        );
                                        if ui.small_button("Quitar").clicked() {
                                            remove_ids.push(task.id);
                                        }
                                    }
                                    TransferStatus::Failed(err) => {
                                        ui.label(
                                            RichText::new(format!("Error: {err}"))
                                                .color(Color32::from_rgb(245, 115, 115)),
                                        );
                                        if ui.small_button("Quitar").clicked() {
                                            remove_ids.push(task.id);
                                        }
                                    }
                                }
                            });
                        }
                        if !remove_ids.is_empty() {
                            self.transfers.retain(|t| !remove_ids.contains(&t.id));
                        }
                    });
            });
    }

    fn render_firewall_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.show_firewall_modal;
        let cmd_preview =
            display_firewall_command(self.server_port, self.firewall_include_public);

        egui::Window::new("Configurar Firewall de Windows")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(560.0, 320.0))
            .show(ctx, |ui| {
                ui.label(
                    "Para que otro equipo en tu mismo Wi-Fi pueda ver tu escritorio virtual y descargar archivos, Windows Defender Firewall debe permitir conexiones TCP entrantes hacia esta aplicación.",
                );
                ui.add_space(8.0);

                ui.checkbox(
                    &mut self.firewall_include_public,
                    "Permitir también si Windows detecta mi Wi-Fi como 'Red Pública'",
                );
                ui.add_space(6.0);

                ui.label(RichText::new("Comando que se ejecutará tras tu confirmación:").strong());
                Frame::new()
                    .fill(Color32::from_rgb(14, 17, 24))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&cmd_preview)
                                    .monospace()
                                    .size(11.5)
                                    .color(Color32::from_rgb(180, 215, 255)),
                            )
                            .wrap(),
                        );
                    });

                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Guía manual: Seguridad de Windows → Firewall y protección de red → Configuración avanzada → Reglas de entrada → Nueva regla (Puerto TCP 45890 o Programa).",
                    )
                    .small()
                    .color(Color32::from_rgb(160, 170, 190)),
                );

                if let Some(msg) = &self.firewall_feedback {
                    ui.add_space(6.0);
                    ui.label(RichText::new(msg).color(Color32::from_rgb(245, 200, 120)));
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.firewall_busy,
                            egui::Button::new("Confirmar y aplicar (pedirá permiso UAC)"),
                        )
                        .clicked()
                    {
                        self.trigger_firewall_apply(ctx.clone());
                    }

                    if ui.button("Copiar comando").clicked() {
                        ctx.copy_text(cmd_preview);
                        self.firewall_feedback = Some("Comando copiado al portapapeles.".to_string());
                    }

                    if ui.button("Volver a comprobar").clicked() {
                        self.firewall_status = FirewallStatus::Checking;
                        self.trigger_firewall_check(ctx.clone());
                    }
                });
            });

        if !open {
            self.show_firewall_modal = false;
        }
    }
}

fn configure_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(visuals);
}

fn grid_slot(index: usize) -> [f32; 2] {
    let cols = 5usize;
    let col = index % cols;
    let row = index / cols;
    [24.0 + col as f32 * 140.0, 24.0 + row as f32 * 126.0]
}

fn paint_desktop_grid(painter: &egui::Painter, rect: Rect, is_remote: bool) {
    let bg = if is_remote {
        Color32::from_rgb(17, 22, 34)
    } else {
        Color32::from_rgb(18, 24, 30)
    };
    painter.rect_filled(rect, CornerRadius::same(8), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, Color32::from_rgb(40, 48, 66)),
        StrokeKind::Inside,
    );

    let step = 32.0;
    let dot_color = Color32::from_rgba_unmultiplied(120, 140, 180, 28);
    let mut x = rect.min.x + 20.0;
    while x < rect.max.x - 10.0 {
        let mut y = rect.min.y + 20.0;
        while y < rect.max.y - 10.0 {
            painter.circle_filled(Pos2::new(x, y), 1.1, dot_color);
            y += step;
        }
        x += step;
    }
}

fn draw_desktop_file_card(
    painter: &egui::Painter,
    rect: Rect,
    name: &str,
    extension: &str,
    size: u64,
    available: bool,
    hovered: bool,
) {
    let bg = if !available {
        Color32::from_rgba_unmultiplied(46, 26, 30, 210)
    } else if hovered {
        Color32::from_rgba_unmultiplied(44, 58, 84, 235)
    } else {
        Color32::from_rgba_unmultiplied(28, 35, 50, 215)
    };
    let border = if !available {
        Stroke::new(1.2, Color32::from_rgb(190, 75, 80))
    } else if hovered {
        Stroke::new(1.5, Color32::from_rgb(105, 165, 255))
    } else {
        Stroke::new(1.0, Color32::from_rgb(56, 68, 92))
    };

    painter.rect_filled(rect, CornerRadius::same(8), bg);
    painter.rect_stroke(rect, CornerRadius::same(8), border, StrokeKind::Inside);

    // Draw document sheet icon
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.min.y + 34.0),
        Vec2::new(36.0, 44.0),
    );
    let sheet_color = if available {
        Color32::from_rgb(228, 235, 248)
    } else {
        Color32::from_rgb(130, 120, 125)
    };
    painter.rect_filled(icon_rect, CornerRadius::same(4), sheet_color);

    // Colored extension tag on icon
    let ext_upper = if extension.is_empty() {
        "FILE".to_string()
    } else {
        extension.chars().take(4).collect::<String>().to_uppercase()
    };
    let badge_color = extension_badge_color(extension, available);
    let badge_rect = Rect::from_min_size(
        Pos2::new(icon_rect.min.x - 4.0, icon_rect.max.y - 17.0),
        Vec2::new(44.0, 15.0),
    );
    painter.rect_filled(badge_rect, CornerRadius::same(3), badge_color);
    painter.text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        ext_upper,
        FontId::monospace(9.5),
        Color32::WHITE,
    );

    // Truncated file name
    let short_name = truncate_middle(name, 16);
    painter.text(
        Pos2::new(rect.center().x, rect.min.y + 72.0),
        Align2::CENTER_CENTER,
        short_name,
        FontId::proportional(12.0),
        if available {
            Color32::from_rgb(235, 240, 252)
        } else {
            Color32::from_rgb(210, 150, 155)
        },
    );

    // Size or unavailable status
    let sub = if available {
        format_bytes(size)
    } else {
        "No disponible".to_string()
    };
    painter.text(
        Pos2::new(rect.center().x, rect.min.y + 92.0),
        Align2::CENTER_CENTER,
        sub,
        FontId::proportional(10.5),
        if available {
            Color32::from_rgb(145, 162, 192)
        } else {
            Color32::from_rgb(240, 120, 120)
        },
    );
}

fn extension_badge_color(ext: &str, available: bool) -> Color32 {
    if !available {
        return Color32::from_rgb(155, 58, 62);
    }
    match ext {
        "pdf" => Color32::from_rgb(196, 56, 56),
        "zip" | "rar" | "7z" => Color32::from_rgb(186, 132, 38),
        "png" | "jpg" | "jpeg" | "webp" | "gif" => Color32::from_rgb(56, 148, 110),
        "mp4" | "mkv" | "mov" => Color32::from_rgb(138, 82, 196),
        "txt" | "md" | "doc" | "docx" => Color32::from_rgb(52, 118, 204),
        _ => Color32::from_rgb(76, 94, 126),
    }
}

fn truncate_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let head = (max_chars.saturating_sub(3)) / 2 + 2;
    let tail = max_chars.saturating_sub(head + 3);
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}...{end}")
}

fn reveal_in_explorer(path: &std::path::Path) {
    let arg = format!("/select,{}", path.display());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}
