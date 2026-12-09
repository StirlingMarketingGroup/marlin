mod clipboard;
mod commands;
mod delete_entry;
mod fs_utils;
mod fs_watcher;
pub mod locations;
#[cfg(target_os = "macos")]
mod macos_icons;
mod macos_security;
mod menu;
mod mount_address;
mod mount_helper;
#[cfg(target_os = "macos")]
mod native_drag;
mod plugins;
mod state;
mod thumbnails;

use state::{DirectoryStreamState, FolderSizeState, MenuState, TrashUndoState};
use std::sync::Mutex;
use std::sync::OnceLock;

pub fn ensure_rustls_crypto_provider() {
    static PROVIDER_ONCE: OnceLock<()> = OnceLock::new();
    PROVIDER_ONCE.get_or_init(|| {
        // rustls 0.23 requires explicitly selecting a CryptoProvider when both aws-lc-rs and ring
        // are compiled in. Installing aws-lc-rs avoids runtime panics in networked providers
        // (e.g. Google Drive), and it is the one with post-quantum key exchange.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(target_os = "linux")]
fn apply_linux_menu_css() {
    static CSS_ONCE: OnceLock<()> = OnceLock::new();
    CSS_ONCE.get_or_init(|| {
        use gtk::prelude::*;

        if !gtk::is_initialized() && !gtk::is_initialized_main_thread() {
            return;
        }

        const MENU_CSS: &str = r#"
            menu menuitem {
                padding-left: 6px;
            }

            menu menuitem > box {
                margin-left: -28px;
                padding-left: 0;
            }

            menu menuitem > box > image {
                margin-right: 6px;
            }

            menu menuitem > box > label,
            menu menuitem > box > accel-label {
                margin-left: 0;
            }
        "#;

        let provider = gtk::CssProvider::new();
        if provider.load_from_data(MENU_CSS.as_bytes()).is_err() {
            log::warn!("Failed to load menu CSS override for Linux");
            return;
        }

        if let Some(screen) = gtk::gdk::Screen::default() {
            gtk::StyleContext::add_provider_for_screen(
                &screen,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        } else {
            log::warn!("Failed to acquire default GDK screen for menu CSS application");
        }
    });
}
use tauri::Manager;

#[cfg(all(feature = "app-test", not(debug_assertions)))]
compile_error!("The `app-test` feature opens a control port. Build it in debug only.");

/// A permanent delete holds one open folder per level in progress on each of its threads,
/// and macOS starts an app with room for 256 open files.
#[cfg(not(target_os = "windows"))]
fn raise_open_file_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

    // Well below the usual hard limit, because the apps Marlin opens inherit it.
    const OPEN_FILES: u64 = 4096;
    let limit = getrlimit(Resource::Nofile);
    let wanted = limit
        .maximum
        .map_or(OPEN_FILES, |maximum| maximum.min(OPEN_FILES));
    if limit.current.is_none_or(|current| current >= wanted) {
        return;
    }
    if let Err(err) = setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(wanted),
            maximum: limit.maximum,
        },
    ) {
        log::warn!("Failed to raise the open file limit: {err}");
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    ensure_rustls_crypto_provider();
    // The test app keeps secrets in the test keychain, shared with its mount helper, never the real one.
    #[cfg(feature = "app-test")]
    marlin_test_keychain::install_for_app_test();
    let builder = tauri::Builder::default();
    // Registered on the builder, not in `setup`: the plugin adds a script to each webview as it is created.
    #[cfg(feature = "app-test")]
    let builder = builder.plugin(tauri_plugin_wdio_webdriver::init());
    let app = builder
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_decorum::init())
        .plugin(tauri_plugin_drag::init())
        .plugin({
            #[cfg(target_os = "macos")]
            {
                tauri_plugin_macos_permissions::init()
            }
            #[cfg(not(target_os = "macos"))]
            {
                // No-op plugin for non-macOS platforms
                tauri::plugin::Builder::<_, ()>::new("macos-permissions-noop").build()
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_home_directory,
            commands::get_disk_usage,
            commands::get_git_status,
            commands::read_directory,
            commands::read_directory_streaming_command,
            commands::cancel_directory_stream,
            commands::get_file_metadata,
            commands::resolve_symlink_parent_command,
            commands::create_folder,
            commands::create_file,
            commands::create_nested_folders,
            commands::create_directory_command,
            commands::delete_file,
            commands::delete_cut_original,
            commands::trash_paths,
            commands::undo_trash,
            commands::delete_paths_permanently,
            commands::rename_file,
            commands::move_file,
            commands::extract_archive,
            commands::extract_archive_entry_to_temp,
            commands::compress_to_zip,
            commands::open_path_with,
            commands::get_system_accent_color,
            commands::get_application_icon,
            commands::update_hidden_files_menu,
            commands::update_folders_first_menu,
            commands::update_sort_menu_state,
            commands::get_system_drives,
            commands::eject_drive,
            commands::initialize_thumbnail_service,
            commands::request_thumbnail,
            commands::cancel_thumbnail,
            commands::cancel_all_thumbnails,
            commands::get_thumbnail_cache_stats,
            commands::clear_thumbnail_cache,
            commands::reveal_in_file_browser,
            commands::open_path,
            commands::open_paths,
            commands::new_window,
            commands::open_folder_size_window,
            commands::folder_size_window_ready,
            commands::folder_size_window_unready,
            commands::show_archive_progress_window,
            commands::hide_archive_progress_window,
            commands::archive_progress_window_ready,
            commands::archive_progress_window_unready,
            commands::show_compress_progress_window,
            commands::hide_compress_progress_window,
            commands::compress_progress_window_ready,
            commands::compress_progress_window_unready,
            commands::show_delete_progress_window,
            commands::hide_delete_progress_window,
            commands::delete_progress_window_ready,
            commands::delete_progress_window_unready,
            commands::show_clipboard_progress_window,
            commands::hide_clipboard_progress_window,
            commands::clipboard_progress_window_ready,
            commands::clipboard_progress_window_unready,
            commands::open_smb_connect_window,
            commands::hide_smb_connect_window,
            commands::show_smb_connect_window,
            commands::smb_connect_window_ready,
            commands::smb_connect_window_connected,
            commands::smb_connect_window_unready,
            commands::open_permissions_window,
            commands::open_preferences_window,
            commands::show_native_context_menu,
            commands::calculate_folder_size,
            commands::cancel_folder_size_calculation,
            commands::authorize_folder_access,
            commands::render_svg_to_png,
            commands::read_preferences,
            commands::get_dir_prefs,
            commands::set_dir_prefs,
            commands::set_global_prefs,
            commands::clear_all_dir_prefs,
            commands::set_last_dir,
            commands::toggle_menu_visibility,
            commands::start_native_drag,
            commands::start_watching_directory,
            commands::stop_watching_directory,
            commands::stop_all_watchers,
            commands::is_watching_directory,
            commands::get_watched_directories,
            commands::get_pinned_directories,
            commands::add_pinned_directory,
            commands::remove_pinned_directory,
            commands::reorder_pinned_directories,
            commands::paste_items_to_location,
            commands::clipboard_paste_image_to_location,
            commands::resolve_drop_operation,
            // Google Drive integration
            commands::get_google_accounts,
            commands::add_google_account,
            commands::remove_google_account,
            commands::resolve_google_drive_url,
            commands::download_gdrive_file,
            commands::fetch_gdrive_url,
            commands::get_downloads_dir,
            commands::get_temp_dir,
            commands::extract_gdrive_archive,
            commands::get_gdrive_folder_id,
            commands::resolve_gdrive_folder_url,
            // SMB network share integration
            commands::get_smb_servers,
            commands::add_smb_server,
            commands::remove_smb_server,
            commands::download_smb_file,
            // SFTP server integration
            commands::get_sftp_servers,
            commands::add_sftp_server,
            commands::remove_sftp_server,
            commands::test_sftp_connection,
            commands::get_sftp_unknown_host_key,
            commands::trust_sftp_host_key,
            commands::download_sftp_file,
            commands::open_sftp_connect_window,
            commands::hide_sftp_connect_window,
            commands::show_sftp_connect_window,
            commands::sftp_connect_window_ready,
            commands::sftp_connect_window_connected,
            commands::sftp_connect_window_unready,
            // Mount helper
            mount_helper::list_mounts,
            mount_helper::get_mount_status,
            mount_helper::mount_account,
            mount_helper::unmount_account,
            mount_helper::list_dead_mounts,
            mount_helper::list_unsent_files,
            mount_helper::retry_unsent_file,
            mount_helper::discard_unsent_file,
            mount_helper::locate_in_mount,
            mount_helper::identify_in_mount,
            mount_helper::refresh_mount,
            mount_helper::find_mount,
            mount_address::mount_path_of_address,
            mount_address::mount_path_of_drive_link,
            mount_address::address_of_mount_path,
            commands::show_file_properties,
            plugins::drag_detector::enable_drag_detection,
            plugins::drag_detector::set_drop_zone,
            plugins::drag_detector::simulate_drop,
            // Conflict resolution
            commands::conflict_window_ready,
            commands::conflict_window_unready,
            commands::resolve_conflict,
            // Clipboard operations
            clipboard::clipboard_copy_files,
            clipboard::clipboard_clear,
            clipboard::clipboard_get_contents,
            clipboard::clipboard_paste_image,
            commands::download_and_copy_to_clipboard,
        ])
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }

            // After the log plugin, so a failure is logged; before any command can delete.
            #[cfg(not(target_os = "windows"))]
            raise_open_file_limit();

            // Initialize the file system watcher
            fs_watcher::init_watcher(app.handle().clone());

            if let Err(err) = locations::archive::prune_archive_cache_on_startup() {
                log::warn!("Failed to prune archive cache on startup: {err}");
            }

            // Before any window can ask for an SMB server.
            #[cfg(not(target_os = "windows"))]
            if let Err(err) = marlin_smb_client::servers_path()
                .and_then(|path| marlin_smb_client::migrate_plaintext_passwords(&path))
            {
                log::warn!("Failed to move saved SMB passwords to the keychain: {err}");
            }

            // Position traffic lights similar to Finder's sidebar style
            #[cfg(target_os = "macos")]
            {
                use tauri_plugin_decorum::WebviewWindowExt;
                if let Some(main_window) = app.get_webview_window("main") {
                    // Position traffic lights inside the sidebar area (16px right, 24px down)
                    let _ = main_window.set_traffic_lights_inset(16.0, 24.0);
                }
            }

            // Create and set the menu
            let (
                app_menu,
                show_hidden_item,
                folders_first_item,
                sort_name_item,
                sort_size_item,
                sort_type_item,
                sort_modified_item,
                sort_order_asc_item,
                sort_order_desc_item,
            ) = menu::create_menu(&app.handle())?;
            app.set_menu(app_menu)?;

            #[cfg(target_os = "linux")]
            {
                if let Some(main_window) = app.get_webview_window("main") {
                    if let Err(err) = main_window.set_decorations(false) {
                        log::warn!("Failed to disable window decorations: {err}");
                    }
                    if let Err(err) = main_window.hide_menu() {
                        log::warn!("Failed to hide menu on startup: {err}");
                    }
                }

                apply_linux_menu_css();
            }

            // Store the menu item in managed state
            app.manage(MenuState {
                show_hidden_item: Mutex::new(Some(show_hidden_item)),
                show_hidden_checked: Mutex::new(false),
                folders_first_item: Mutex::new(Some(folders_first_item)),
                folders_first_checked: Mutex::new(true),
                sort_order_asc_checked: Mutex::new(true),
                current_sort_by: Mutex::new("name".to_string()),
                sort_name_item: Mutex::new(Some(sort_name_item)),
                sort_size_item: Mutex::new(Some(sort_size_item)),
                sort_type_item: Mutex::new(Some(sort_type_item)),
                sort_modified_item: Mutex::new(Some(sort_modified_item)),
                sort_asc_item: Mutex::new(Some(sort_order_asc_item)),
                sort_desc_item: Mutex::new(Some(sort_order_desc_item)),
            });

            app.manage(FolderSizeState::default());
            app.manage(TrashUndoState::default());
            app.manage(DirectoryStreamState::default());

            Ok(())
        })
        .on_menu_event(|app, event| {
            menu::handle_menu_event(app, &event);
        })
        .on_window_event(|window, event| {
            #[cfg(target_os = "macos")]
            {
                use tauri::Manager;
                use tauri_plugin_decorum::WebviewWindowExt;

                // Reapply traffic light position after events that might reset it
                match event {
                    tauri::WindowEvent::Resized(_)
                    | tauri::WindowEvent::Focused(_)
                    | tauri::WindowEvent::ThemeChanged(_) => {
                        let label = window.label().to_string();
                        if let Some(webview_window) = window.app_handle().get_webview_window(&label)
                        {
                            let _ = webview_window.set_traffic_lights_inset(16.0, 24.0);
                        }
                    }
                    _ => {}
                }
            }

            #[cfg(not(target_os = "macos"))]
            {
                let _ = window;
                let _ = event;
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    // A test run must never take the keyboard from the app the developer is using. macOS never activates a prohibited app: not at launch, and not on `set_focus`. Set here, not in `setup`: tao activates the app at launch, and `setup` runs after that.
    #[cfg(all(feature = "app-test", target_os = "macos"))]
    let app = {
        let mut app = app;
        app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
        app
    };
    app.run(|_app, event| {
        // Fires when the user quits. A rebuild under `npm run tauri dev` kills the process, so the helper outlives that.
        if let tauri::RunEvent::Exit = event {
            mount_helper::stop_at_quit();
        }
    });
}

#[cfg(test)]
mod tests {
    /// The dialog plugin shows `ask` and `message` through rfd. On Linux, every rfd before 0.16.1,
    /// and 0.17.0 to 0.17.2, passes a dialog's text to GTK as a printf format, so a `%` in a file
    /// name garbles the dialog or crashes the app (#749, rfd #343). The `tauri-plugin-dialog` pin
    /// in Cargo.toml keeps rfd on a release with the fix.
    #[test]
    fn rfd_shows_dialog_text_as_written() {
        let lines: Vec<&str> = include_str!("../Cargo.lock").lines().collect();
        let versions: Vec<&str> = lines
            .windows(2)
            .filter(|pair| pair[0] == r#"name = "rfd""#)
            .filter_map(|pair| pair[1].strip_prefix(r#"version = ""#)?.strip_suffix('"'))
            .collect();
        assert!(!versions.is_empty(), "Cargo.lock lists no rfd");
        for version in versions {
            let mut numbers = version
                .split('.')
                .map(|part| part.parse::<u64>().unwrap_or(0));
            let release = (
                numbers.next().unwrap_or(0),
                numbers.next().unwrap_or(0),
                numbers.next().unwrap_or(0),
            );
            let formats_text = release < (0, 16, 1) || ((0, 17, 0)..=(0, 17, 2)).contains(&release);
            assert!(
                !formats_text,
                "rfd {version} reads dialog text as a printf format on Linux (#749). Keep \
                 tauri-plugin-dialog on a release whose rfd has the fix (#779)."
            );
        }
    }
}
