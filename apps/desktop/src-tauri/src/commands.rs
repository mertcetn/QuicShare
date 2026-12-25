use std::path::PathBuf;
use std::sync::Arc;

use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;

use crate::service::DesktopService;
use crate::state::{AppSnapshot, DeviceView, PairingOfferView};
use crate::windows::{open_dropbox_window, open_main_window};

#[tauri::command]
pub fn get_state(service: State<'_, Arc<DesktopService>>) -> AppSnapshot {
    service.snapshot()
}

#[tauri::command]
pub async fn start_pairing_offer(
    service: State<'_, Arc<DesktopService>>,
) -> Result<PairingOfferView, String> {
    service.start_pairing_offer().await
}

#[tauri::command]
pub fn cancel_pairing_offer(service: State<'_, Arc<DesktopService>>) {
    service.cancel_pairing_offer();
}

#[tauri::command]
pub async fn join_pairing_offer(
    service: State<'_, Arc<DesktopService>>,
    addr: String,
    code: String,
) -> Result<DeviceView, String> {
    service.join_pairing_offer(&addr, &code).await
}

#[tauri::command]
pub async fn send_files_to_device(
    service: State<'_, Arc<DesktopService>>,
    device_id: String,
    paths: Vec<String>,
) -> Result<String, String> {
    let path_bufs = paths.into_iter().map(PathBuf::from).collect();
    service.send_files_to_peer(&device_id, path_bufs).await
}

#[tauri::command]
pub async fn pick_files_and_send(
    app: AppHandle,
    service: State<'_, Arc<DesktopService>>,
    device_id: String,
) -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(move || app.dialog().file().blocking_pick_files())
        .await
        .map_err(|e| format!("file picker failed: {e}"))?;

    let Some(files) = picked else {
        return Ok(None);
    };
    let mut paths = Vec::with_capacity(files.len());
    for file in files {
        match file.into_path() {
            Ok(path) => paths.push(path),
            Err(err) => return Err(format!("Unsupported file path: {err}")),
        }
    }
    if paths.is_empty() {
        return Ok(None);
    }
    let job_id = service.send_files_to_peer(&device_id, paths).await?;
    Ok(Some(job_id))
}

#[tauri::command]
pub fn respond_to_offer(
    service: State<'_, Arc<DesktopService>>,
    transfer_id: String,
    accept: bool,
) -> Result<(), String> {
    service.respond_to_offer(&transfer_id, accept)
}

#[tauri::command]
pub fn cancel_transfer(
    service: State<'_, Arc<DesktopService>>,
    transfer_id: String,
) -> Result<(), String> {
    service.cancel_transfer(&transfer_id)
}

#[tauri::command]
pub fn set_device_clipboard_sync(
    service: State<'_, Arc<DesktopService>>,
    device_id: String,
    enabled: bool,
) -> Result<(), String> {
    service.set_device_clipboard_sync(&device_id, enabled)
}

#[tauri::command]
pub fn set_device_auto_accept(
    service: State<'_, Arc<DesktopService>>,
    device_id: String,
    enabled: bool,
) -> Result<(), String> {
    service.set_device_auto_accept(&device_id, enabled)
}

#[tauri::command]
pub fn remove_device(
    service: State<'_, Arc<DesktopService>>,
    device_id: String,
) -> Result<(), String> {
    service.remove_device(&device_id)
}

#[tauri::command]
pub fn set_global_clipboard_paused(
    service: State<'_, Arc<DesktopService>>,
    paused: bool,
) -> Result<(), String> {
    service.set_global_clipboard_paused(paused)
}

#[tauri::command]
pub fn update_device_name(
    service: State<'_, Arc<DesktopService>>,
    name: String,
) -> Result<(), String> {
    service.update_device_name(&name)
}

#[tauri::command]
pub async fn pick_download_dir(
    app: AppHandle,
    service: State<'_, Arc<DesktopService>>,
) -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(move || app.dialog().file().blocking_pick_folder())
        .await
        .map_err(|e| format!("folder picker failed: {e}"))?;
    let Some(folder) = picked else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|e| format!("Unsupported directory path: {e}"))?;
    let display = path.display().to_string();
    service.update_download_dir(path).await?;
    Ok(Some(display))
}

#[tauri::command]
pub fn set_last_drop_target(
    service: State<'_, Arc<DesktopService>>,
    device_id: Option<String>,
) -> Result<(), String> {
    service.set_last_drop_target(device_id)
}

#[tauri::command]
pub fn set_autostart(
    app: AppHandle,
    service: State<'_, Arc<DesktopService>>,
    enabled: bool,
) -> Result<(), String> {
    let manager = app.autolaunch();
    if enabled {
        manager.enable().map_err(|e| e.to_string())?;
    } else {
        manager.disable().map_err(|e| e.to_string())?;
    }
    service.notify_state_changed();
    Ok(())
}

#[tauri::command]
pub fn open_dropbox(app: AppHandle) {
    open_dropbox_window(&app);
}

#[tauri::command]
pub fn open_main(app: AppHandle) {
    open_main_window(&app);
}
