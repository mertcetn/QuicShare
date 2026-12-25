use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const DROPBOX_WINDOW_LABEL: &str = "dropbox";

/// Opens the main window (creating its webview lazily if not currently open) and focuses it.
pub fn open_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    let result =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title("QuicShare")
            .inner_size(880.0, 620.0)
            .min_inner_size(680.0, 480.0)
            .center()
            .build();

    if let Err(err) = result {
        tracing::warn!(error = %err, "failed to create main window");
    }
}

/// Opens the always-on-top drop box window (creating its webview lazily if not currently open).
pub fn open_dropbox_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(DROPBOX_WINDOW_LABEL) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    let result = WebviewWindowBuilder::new(
        app,
        DROPBOX_WINDOW_LABEL,
        WebviewUrl::App("dropbox.html".into()),
    )
    .title("QuicShare Drop Box")
    .inner_size(340.0, 270.0)
    .resizable(false)
    .maximizable(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .center()
    .build();

    if let Err(err) = result {
        tracing::warn!(error = %err, "failed to create drop box window");
    }
}

/// Toggles the drop box window open or closed (closing destroys the webview to free memory).
pub fn toggle_dropbox_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(DROPBOX_WINDOW_LABEL) {
        let _ = window.close();
    } else {
        open_dropbox_window(app);
    }
}
