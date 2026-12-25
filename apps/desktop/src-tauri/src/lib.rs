mod commands;
mod service;
mod settings;
mod state;
mod tray;
mod windows;

use std::sync::Arc;

use tauri::{DragDropEvent, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tracing_subscriber::EnvFilter;

use crate::service::DesktopService;
use crate::settings::default_data_dir;
use crate::state::{DragStatePayload, DropStatusPayload};
use crate::tray::setup_tray;
use crate::windows::{DROPBOX_WINDOW_LABEL, open_main_window};

pub const EVENT_DRAG_STATE: &str = "quicshare://drag-state";
pub const EVENT_DROP_STATUS: &str = "quicshare://drop-status";
const BACKGROUND_ARG: &str = "--background";

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

/// Entry point for the QuicShare Tauri 2 desktop application.
pub fn run() {
    init_tracing();

    let start_in_background = std::env::args().any(|arg| arg == BACKGROUND_ARG);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![BACKGROUND_ARG]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            let data_dir = default_data_dir()
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::NotFound, err))?;
            let handle = app.handle().clone();
            let service = tauri::async_runtime::block_on(DesktopService::start(handle, data_dir))
                .map_err(std::io::Error::other)?;

            app.manage(Arc::clone(&service));
            setup_tray(app, service)?;

            // Lazily create the main window only when not launched in background/tray mode.
            if !start_in_background {
                open_main_window(app.handle());
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::start_pairing_offer,
            commands::cancel_pairing_offer,
            commands::join_pairing_offer,
            commands::send_files_to_device,
            commands::pick_files_and_send,
            commands::respond_to_offer,
            commands::cancel_transfer,
            commands::set_device_clipboard_sync,
            commands::set_device_auto_accept,
            commands::remove_device,
            commands::set_global_clipboard_paused,
            commands::update_device_name,
            commands::pick_download_dir,
            commands::set_last_drop_target,
            commands::set_autostart,
            commands::open_dropbox,
            commands::open_main,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build QuicShare desktop application");

    app.run(|app_handle, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            // Closing all windows keeps the lightweight Rust background core + tray alive
            // with zero active webviews. Only explicit Quit (`app.exit(0)`) terminates.
            if code.is_none() {
                api.prevent_exit();
            } else if let Some(service) = app_handle.try_state::<Arc<DesktopService>>() {
                let svc = Arc::clone(service.inner());
                tauri::async_runtime::block_on(svc.shutdown());
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::DragDrop(drag_event),
            ..
        } if label == DROPBOX_WINDOW_LABEL => match drag_event {
            DragDropEvent::Enter { paths, .. } => {
                let _ = app_handle.emit_to(
                    DROPBOX_WINDOW_LABEL,
                    EVENT_DRAG_STATE,
                    DragStatePayload {
                        hovering: true,
                        file_count: paths.len(),
                    },
                );
            }
            DragDropEvent::Leave => {
                let _ = app_handle.emit_to(
                    DROPBOX_WINDOW_LABEL,
                    EVENT_DRAG_STATE,
                    DragStatePayload {
                        hovering: false,
                        file_count: 0,
                    },
                );
            }
            DragDropEvent::Drop { paths, .. } => {
                let _ = app_handle.emit_to(
                    DROPBOX_WINDOW_LABEL,
                    EVENT_DRAG_STATE,
                    DragStatePayload {
                        hovering: false,
                        file_count: 0,
                    },
                );
                let Some(service) = app_handle.try_state::<Arc<DesktopService>>() else {
                    return;
                };
                let snapshot = service.snapshot();
                let target_id = snapshot.last_drop_target.or_else(|| {
                    snapshot
                        .devices
                        .iter()
                        .find(|d| d.connected)
                        .or_else(|| snapshot.devices.first())
                        .map(|d| d.device_id.clone())
                });
                let Some(device_id) = target_id else {
                    let _ = app_handle.emit_to(
                        DROPBOX_WINDOW_LABEL,
                        EVENT_DROP_STATUS,
                        DropStatusPayload {
                            kind: "error".into(),
                            message: "Pair a device first to send files.".into(),
                        },
                    );
                    return;
                };
                let svc = Arc::clone(service.inner());
                let handle = app_handle.clone();
                let count = paths.len();
                tauri::async_runtime::spawn(async move {
                    let payload = match svc.send_files_to_peer(&device_id, paths).await {
                        Ok(_) => DropStatusPayload {
                            kind: "ok".into(),
                            message: format!("Sending {count} file(s)…"),
                        },
                        Err(err) => DropStatusPayload {
                            kind: "error".into(),
                            message: err,
                        },
                    };
                    let _ = handle.emit_to(DROPBOX_WINDOW_LABEL, EVENT_DROP_STATUS, payload);
                });
            }
            _ => {}
        },
        _ => {}
    });
}
