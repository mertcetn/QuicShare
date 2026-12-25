use std::sync::Arc;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuBuilder, MenuItem, PredefinedMenuItem, SubmenuBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Wry};

use crate::service::DesktopService;
use crate::state::{AppSnapshot, format_bytes};
use crate::windows::{open_dropbox_window, open_main_window, toggle_dropbox_window};

pub const TRAY_ID: &str = "quicshare-tray";
const TRAY_ICON_BYTES: &[u8] = include_bytes!("../icons/tray.png");

const MENU_OPEN_MAIN: &str = "open_main";
const MENU_TOGGLE_DROPBOX: &str = "toggle_dropbox";
const MENU_TOGGLE_CLIPBOARD: &str = "toggle_clipboard_pause";
const MENU_QUIT: &str = "quit";
const PREFIX_ACCEPT_OFFER: &str = "offer_accept:";
const PREFIX_REJECT_OFFER: &str = "offer_reject:";
const PREFIX_DROP_TARGET: &str = "drop_target:";

/// Builds the dynamic system tray context menu from the current application snapshot.
pub fn build_tray_menu(app: &AppHandle, snapshot: &AppSnapshot) -> tauri::Result<Menu<Wry>> {
    let open_main = MenuItem::with_id(app, MENU_OPEN_MAIN, "Open QuicShare", true, None::<&str>)?;
    let toggle_drop = MenuItem::with_id(
        app,
        MENU_TOGGLE_DROPBOX,
        "Open Drop Box",
        true,
        None::<&str>,
    )?;
    let pause_clip = CheckMenuItem::with_id(
        app,
        MENU_TOGGLE_CLIPBOARD,
        "Pause Clipboard Sync",
        true,
        snapshot.global_clipboard_paused,
        None::<&str>,
    )?;

    let mut builder = MenuBuilder::new(app)
        .item(&open_main)
        .item(&toggle_drop)
        .separator();

    if !snapshot.pending_offers.is_empty() {
        let header = MenuItem::with_id(
            app,
            "pending_header",
            format!("Pending Offers ({})", snapshot.pending_offers.len()),
            false,
            None::<&str>,
        )?;
        builder = builder.item(&header);
        for offer in &snapshot.pending_offers {
            let total = format_bytes(offer.total_bytes);
            let accept_label = format!(
                "Accept: {} ({} file(s), {})",
                offer.peer_name,
                offer.files.len(),
                total
            );
            let reject_label = format!("Reject: {}", offer.peer_name);
            let accept_item = MenuItem::with_id(
                app,
                format!("{PREFIX_ACCEPT_OFFER}{}", offer.transfer_id),
                accept_label,
                true,
                None::<&str>,
            )?;
            let reject_item = MenuItem::with_id(
                app,
                format!("{PREFIX_REJECT_OFFER}{}", offer.transfer_id),
                reject_label,
                true,
                None::<&str>,
            )?;
            builder = builder.item(&accept_item).item(&reject_item);
        }
        builder = builder.separator();
    }

    builder = builder.item(&pause_clip).separator();

    let mut devices_sub = SubmenuBuilder::new(app, "Paired Devices");
    if snapshot.devices.is_empty() {
        let empty = MenuItem::with_id(app, "no_devices", "No paired devices", false, None::<&str>)?;
        devices_sub = devices_sub.item(&empty);
    } else {
        for device in &snapshot.devices {
            let status = if device.connected {
                "Connected"
            } else if device.discovered {
                "On LAN"
            } else {
                "Offline"
            };
            let item = MenuItem::with_id(
                app,
                format!("{PREFIX_DROP_TARGET}{}", device.device_id),
                format!("{} — {}", device.device_name, status),
                true,
                None::<&str>,
            )?;
            devices_sub = devices_sub.item(&item);
        }
    }
    let devices_menu = devices_sub.build()?;

    let quit = MenuItem::with_id(app, MENU_QUIT, "Quit QuicShare", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;

    builder.item(&devices_menu).item(&sep).item(&quit).build()
}

/// Initializes the system tray icon and wires menu & left-click actions.
pub fn setup_tray(app: &App, service: Arc<DesktopService>) -> tauri::Result<()> {
    let icon = Image::from_bytes(TRAY_ICON_BYTES)?;
    let snapshot = service.snapshot();
    let menu = build_tray_menu(app.handle(), &snapshot)?;

    let menu_service = Arc::clone(&service);
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("QuicShare")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| {
            let id = event.id().as_ref();
            if id == MENU_OPEN_MAIN {
                open_main_window(app);
            } else if id == MENU_TOGGLE_DROPBOX {
                toggle_dropbox_window(app);
            } else if id == MENU_TOGGLE_CLIPBOARD {
                let paused = !menu_service.snapshot().global_clipboard_paused;
                if let Err(err) = menu_service.set_global_clipboard_paused(paused) {
                    tracing::warn!(error = %err, "failed to toggle clipboard pause from tray");
                }
            } else if let Some(tid) = id.strip_prefix(PREFIX_ACCEPT_OFFER) {
                if let Err(err) = menu_service.respond_to_offer(tid, true) {
                    tracing::warn!(error = %err, "failed to accept offer from tray");
                }
            } else if let Some(tid) = id.strip_prefix(PREFIX_REJECT_OFFER) {
                if let Err(err) = menu_service.respond_to_offer(tid, false) {
                    tracing::warn!(error = %err, "failed to reject offer from tray");
                }
            } else if let Some(dev_id) = id.strip_prefix(PREFIX_DROP_TARGET) {
                let _ = menu_service.set_last_drop_target(Some(dev_id.to_owned()));
                open_dropbox_window(app);
            } else if id == MENU_QUIT {
                let svc = Arc::clone(&menu_service);
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    svc.shutdown().await;
                    handle.exit(0);
                });
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_dropbox_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

/// Rebuilds and replaces the tray context menu from an updated snapshot.
pub fn refresh_tray(app: &AppHandle, snapshot: &AppSnapshot) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    match build_tray_menu(app, snapshot) {
        Ok(menu) => {
            if let Err(err) = tray.set_menu(Some(menu)) {
                tracing::debug!(error = %err, "failed to update tray menu");
            }
        }
        Err(err) => {
            tracing::debug!(error = %err, "failed to rebuild tray menu");
        }
    }
}
