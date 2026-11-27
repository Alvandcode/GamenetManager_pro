/* Gamenet Manager Pro - Tauri build entry point.
 *
 * Every Electron main.js responsibility lives either here (process-level:
 * single instance, window state) or in commands.rs (the full IPC surface the
 * renderer expects). The webview only ever talks to commands.rs through the
 * sandboxed invoke bridge, exactly like the Electron preload did. */
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
fn run() {
    tauri::Builder::default()
        /* second launch just focuses the existing window - same as the Electron
         * requestSingleInstanceLock() behaviour (no double timers / writes) */
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            use tauri::Manager;
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        /* restore/save window bounds (was saveWindowState() + loadWindowState()) */
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .plugin(tauri_plugin_opener::init())
        /* Emergency recovery: `gamenet-manager.exe --recover-admin` clears the
         * operator credentials + login lockout on the NEXT page load, so an
         * operator who forgot their password can log in again with the default
         * admin/1234 (rotation flow then forces a real password). Shop data is
         * NOT touched - only the three auth keys. */
        .on_page_load(|webview, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished
                && std::env::args().any(|a| a == "--recover-admin")
            {
                let _ = webview.eval(
                    "try{['alvand_operators','alvand_currentOperator','alvand_loginLock'].forEach(function(k){try{localStorage.removeItem(k)}catch(e){}});try{sessionStorage.clear()}catch(e){}}catch(e){}",
                );
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::backup_write,
            commands::backup_read,
            commands::get_paths,
            commands::device_fingerprint,
            commands::device_fingerprint_legacy,
            commands::license_clock,
            commands::open_external,
            commands::sms_send,
            commands::agent_request,
            commands::pos_request,
            commands::secret_encrypt,
            commands::secret_decrypt,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Gamenet Manager Pro");
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn main() {
    run();
}
