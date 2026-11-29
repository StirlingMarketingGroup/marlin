use tauri::{
    menu::{AboutMetadata, CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, SubmenuBuilder},
    AppHandle, Emitter, Manager, Runtime,
};
use tauri_plugin_opener::OpenerExt;

const GITHUB_REPO_URL: &str = "https://github.com/StirlingMarketingGroup/marlin";

/// The permanent delete's name in the File menu and the file context menu. macOS uses
/// Finder's, which ends in "…" because it asks first.
pub fn delete_permanently_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Delete Immediately…"
    } else {
        "Delete Permanently"
    }
}

/// Create a minimal menu with native Edit items for child/utility windows.
/// Uses PredefinedMenuItem so Cmd+C/X/V/A work natively in text inputs
/// without being intercepted by the main window's custom accelerators.
pub fn create_child_window_menu<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<tauri::menu::Menu<R>, tauri::Error> {
    let edit_submenu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .separator()
        .select_all()
        .build()?;

    let menu = MenuBuilder::new(app).item(&edit_submenu).build()?;

    Ok(menu)
}

pub fn create_menu<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<
    (
        tauri::menu::Menu<R>,
        tauri::menu::CheckMenuItem<R>, // show_hidden
        tauri::menu::CheckMenuItem<R>, // folders_first
        tauri::menu::CheckMenuItem<R>, // sort_name
        tauri::menu::CheckMenuItem<R>, // sort_size
        tauri::menu::CheckMenuItem<R>, // sort_type
        tauri::menu::CheckMenuItem<R>, // sort_modified
        tauri::menu::CheckMenuItem<R>, // sort_order_asc
        tauri::menu::CheckMenuItem<R>, // sort_order_desc
    ),
    tauri::Error,
> {
    #[cfg(target_os = "macos")]
    let preferences_item = MenuItemBuilder::with_id("menu:preferences", "Preferences...")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;

    #[cfg(not(target_os = "macos"))]
    let preferences_item = MenuItemBuilder::with_id("menu:preferences", "Settings...")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;

    // Create App submenu (appears under app name on macOS)
    #[cfg(target_os = "macos")]
    let app_submenu = SubmenuBuilder::new(app, "Marlin")
        .about(Some(AboutMetadata {
            name: Some("Marlin".to_string()),
            version: Some("0.1.0".to_string()),
            ..Default::default()
        }))
        .separator()
        .item(&preferences_item)
        .text("menu:reset_folder_defaults", "Reset Folder Defaults...")
        .text("menu:clear_thumbnail_cache", "Clear Thumbnail Cache...")
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .separator()
        .quit()
        .build()?;

    #[cfg(not(target_os = "macos"))]
    let app_submenu = SubmenuBuilder::new(app, "Marlin")
        .about(Some(AboutMetadata {
            name: Some("Marlin".to_string()),
            version: Some("0.1.0".to_string()),
            ..Default::default()
        }))
        .separator()
        .text("menu:reset_folder_defaults", "Reset Folder Defaults...")
        .text("menu:clear_thumbnail_cache", "Clear Thumbnail Cache...")
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .separator()
        .quit()
        .build()?;

    // Create New Window menu item with accelerator
    let new_window_item = MenuItemBuilder::with_id("menu:new_window", "New Window")
        .accelerator("CmdOrCtrl+N")
        .build(app)?;
    let new_folder_item = MenuItemBuilder::with_id("menu:new_folder", "New Folder")
        .accelerator("CmdOrCtrl+Shift+N")
        .build(app)?;
    let new_file_item = MenuItemBuilder::with_id("menu:new_file", "New File")
        .accelerator("CmdOrCtrl+Alt+N")
        .build(app)?;

    let open_selected_item = MenuItemBuilder::with_id("menu:open_selected", "Open")
        .accelerator("CmdOrCtrl+O")
        .build(app)?;

    // Get Info / Properties menu item
    let get_info_label = if cfg!(target_os = "macos") {
        "Get Info"
    } else {
        "Properties"
    };
    let get_info_item = MenuItemBuilder::with_id("menu:get_info", get_info_label)
        .accelerator("CmdOrCtrl+I")
        .build(app)?;

    // Finder's keys. On macOS the page sees a key before the menu, so a text field keeps
    // Cmd+Backspace. On Windows and Linux the menu sees a key first (the accelerator table,
    // GTK's window accelerators), and a plain Delete there would take the key from the rename
    // box. So those items show no key, and App.tsx handles Delete and Shift+Delete.
    let trash_item = MenuItemBuilder::with_id("menu:trash_selected", "Move to Trash");
    let delete_permanently_item = MenuItemBuilder::with_id(
        "menu:delete_selected_permanently",
        delete_permanently_label(),
    );
    #[cfg(target_os = "macos")]
    let (trash_item, delete_permanently_item) = (
        trash_item.accelerator("Cmd+Backspace"),
        delete_permanently_item.accelerator("Cmd+Alt+Backspace"),
    );
    let trash_item = trash_item.build(app)?;
    let delete_permanently_item = delete_permanently_item.build(app)?;

    // Create File submenu
    #[cfg(target_os = "macos")]
    let file_submenu = SubmenuBuilder::new(app, "File")
        .item(&new_window_item)
        .separator()
        .item(&new_file_item)
        .item(&new_folder_item)
        .separator()
        .item(&open_selected_item)
        .item(&get_info_item)
        .separator()
        .item(&trash_item)
        .item(&delete_permanently_item)
        .separator()
        .text("menu:refresh", "Refresh")
        .separator()
        .close_window()
        .build()?;

    #[cfg(not(target_os = "macos"))]
    let file_submenu = SubmenuBuilder::new(app, "File")
        .item(&new_window_item)
        .separator()
        .item(&preferences_item)
        .separator()
        .item(&new_file_item)
        .item(&new_folder_item)
        .separator()
        .item(&open_selected_item)
        .item(&get_info_item)
        .separator()
        .item(&trash_item)
        .item(&delete_permanently_item)
        .separator()
        .text("menu:refresh", "Refresh")
        .separator()
        .close_window()
        .build()?;

    // Use native PredefinedMenuItem for clipboard operations so that text
    // paste/copy/cut work correctly in input fields (WebKit's WKWebView
    // doesn't support document.execCommand('paste')). File clipboard
    // operations (Cmd+C/X/V on selected files) are handled in JS keydown.
    let edit_submenu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .separator()
        .select_all()
        .build()?;

    // Create the Show Hidden Files checkbox with explicit unchecked state
    let show_hidden_item = CheckMenuItemBuilder::with_id("menu:toggle_hidden", "Show Hidden Files")
        .checked(false) // Explicitly set to unchecked to match store default
        .build(app)?;

    // Clone for returning (we need to return a copy for storing in state)
    let show_hidden_clone = show_hidden_item.clone();

    // Create Folders on Top checkbox (enabled by default)
    let folders_first_item = CheckMenuItemBuilder::with_id("menu:folders_first", "Folders on Top")
        .checked(true)
        .build(app)?;
    let folders_first_clone = folders_first_item.clone();

    // Build Sort submenu with checkable items
    let sort_name_item = CheckMenuItemBuilder::with_id("menu:sort_name", "Name")
        .checked(true)
        .build(app)?;
    let sort_size_item = CheckMenuItemBuilder::with_id("menu:sort_size", "Size")
        .checked(false)
        .build(app)?;
    let sort_type_item = CheckMenuItemBuilder::with_id("menu:sort_type", "Type")
        .checked(false)
        .build(app)?;
    let sort_modified_item = CheckMenuItemBuilder::with_id("menu:sort_modified", "Date Modified")
        .checked(false)
        .build(app)?;

    let sort_order_asc_item = CheckMenuItemBuilder::with_id("menu:sort_order_asc", "Ascending")
        .checked(true)
        .build(app)?;
    let sort_order_desc_item = CheckMenuItemBuilder::with_id("menu:sort_order_desc", "Descending")
        .checked(false)
        .build(app)?;

    let sort_submenu = SubmenuBuilder::new(app, "Sort by")
        .item(&sort_name_item)
        .item(&sort_size_item)
        .item(&sort_type_item)
        .item(&sort_modified_item)
        .separator()
        .item(&sort_order_asc_item)
        .item(&sort_order_desc_item)
        .build()?;

    // Create View submenu
    let view_submenu = SubmenuBuilder::new(app, "View")
        .text("menu:view_grid", "as Grid")
        .text("menu:view_list", "as List")
        .separator()
        .item(&show_hidden_item)
        .item(&folders_first_item)
        .separator()
        .item(&sort_submenu)
        .build()?;

    // Create Window submenu
    let window_submenu = SubmenuBuilder::new(app, "Window")
        .minimize()
        .separator()
        .fullscreen()
        .build()?;

    let help_submenu = SubmenuBuilder::new(app, "Help")
        .text("menu:view_github", "View on GitHub")
        .build()?;

    // Build the complete menu with all submenus
    let menu = MenuBuilder::new(app)
        .items(&[
            &app_submenu,
            &file_submenu,
            &edit_submenu,
            &view_submenu,
            &window_submenu,
            &help_submenu,
        ])
        .build()?;

    Ok((
        menu,
        show_hidden_clone,
        folders_first_clone,
        sort_name_item,
        sort_size_item,
        sort_type_item,
        sort_modified_item,
        sort_order_asc_item,
        sort_order_desc_item,
    ))
}

pub fn handle_menu_event<R: Runtime>(app: &AppHandle<R>, event: &tauri::menu::MenuEvent) {
    let event_id = event.id().0.as_str();
    match event_id {
        "menu:preferences" => {
            let _ = app.emit("menu:preferences", ());
        }
        "menu:toggle_hidden" => {
            // Read and toggle the stored checked state, update the menu item, then emit the new value
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            let new_checked = {
                let mut checked_guard = state
                    .show_hidden_checked
                    .lock()
                    .expect("lock menu checked state");
                *checked_guard = !*checked_guard;
                *checked_guard
            };
            if let Ok(item_guard) = state.show_hidden_item.lock() {
                if let Some(ref item) = *item_guard {
                    let _ = item.set_checked(new_checked);
                }
            }
            let _ = app.emit("menu:toggle_hidden", new_checked);
        }
        "menu:view_list" => {
            let _ = app.emit("menu:view_list", ());
        }
        "menu:view_grid" => {
            let _ = app.emit("menu:view_grid", ());
        }
        "menu:sort_name" => {
            // Update check states and emit
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut sb) = state.current_sort_by.lock() {
                *sb = "name".to_string();
            }
            if let Ok(item) = state.sort_name_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            if let Ok(item) = state.sort_size_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_type_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_modified_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            let _ = app.emit("menu:sort_name", ());
        }
        "menu:sort_size" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut sb) = state.current_sort_by.lock() {
                *sb = "size".to_string();
            }
            if let Ok(item) = state.sort_name_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_size_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            if let Ok(item) = state.sort_type_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_modified_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            let _ = app.emit("menu:sort_size", ());
        }
        "menu:sort_type" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut sb) = state.current_sort_by.lock() {
                *sb = "type".to_string();
            }
            if let Ok(item) = state.sort_name_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_size_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_type_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            if let Ok(item) = state.sort_modified_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            let _ = app.emit("menu:sort_type", ());
        }
        "menu:sort_modified" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut sb) = state.current_sort_by.lock() {
                *sb = "modified".to_string();
            }
            if let Ok(item) = state.sort_name_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_size_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_type_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_modified_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            let _ = app.emit("menu:sort_modified", ());
        }
        "menu:sort_order_asc" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut asc) = state.sort_order_asc_checked.lock() {
                *asc = true;
            }
            if let Ok(item) = state.sort_asc_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            if let Ok(item) = state.sort_desc_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            let _ = app.emit("menu:sort_order_asc", ());
        }
        "menu:sort_order_desc" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut asc) = state.sort_order_asc_checked.lock() {
                *asc = false;
            }
            if let Ok(item) = state.sort_asc_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(false);
                }
            }
            if let Ok(item) = state.sort_desc_item.lock() {
                if let Some(i) = &*item {
                    let _ = i.set_checked(true);
                }
            }
            let _ = app.emit("menu:sort_order_desc", ());
        }
        "menu:refresh" => {
            let _ = app.emit("menu:refresh", ());
        }
        "menu:new_folder" => {
            let _ = app.emit("menu:new_folder", ());
        }
        "menu:new_file" => {
            let _ = app.emit("menu:new_file", ());
        }
        "menu:new_window" => {
            let _ = app.emit("menu:new_window", ());
        }
        "menu:view_github" => {
            if let Err(error) = app.opener().open_url(GITHUB_REPO_URL, None::<&str>) {
                log::warn!("Failed to open GitHub repo page: {error}");
            }
        }
        "ctx:toggle_hidden" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            let new_checked = {
                let mut checked_guard = state
                    .show_hidden_checked
                    .lock()
                    .expect("lock menu checked state");
                *checked_guard = !*checked_guard;
                *checked_guard
            };
            if let Ok(item_guard) = state.show_hidden_item.lock() {
                if let Some(ref item) = *item_guard {
                    let _ = item.set_checked(new_checked);
                }
            }
            let _ = app.emit("menu:toggle_hidden", new_checked);
            // Also emit a contextual event for clients that listen to ctx-specific events
            let _ = app.emit("ctx:toggle_hidden", new_checked);
        }
        "ctx:folders_first" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            let new_checked = {
                let mut checked_guard = state
                    .folders_first_checked
                    .lock()
                    .expect("lock menu checked state");
                *checked_guard = !*checked_guard;
                *checked_guard
            };
            if let Ok(item_guard) = state.folders_first_item.lock() {
                if let Some(ref item) = *item_guard {
                    let _ = item.set_checked(new_checked);
                }
            }
            let _ = app.emit("menu:folders_first", new_checked);
            let _ = app.emit("ctx:folders_first", new_checked);
        }
        "ctx:sort_name" => {
            let _ = app.emit("menu:sort_name", ());
        }
        "ctx:sort_size" => {
            let _ = app.emit("menu:sort_size", ());
        }
        "ctx:sort_type" => {
            let _ = app.emit("menu:sort_type", ());
        }
        "ctx:sort_modified" => {
            let _ = app.emit("menu:sort_modified", ());
        }
        "ctx:sort_order_asc" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut asc) = state.sort_order_asc_checked.lock() {
                *asc = true;
            }
            let _ = app.emit("menu:sort_order_asc", ());
        }
        "ctx:sort_order_desc" => {
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            if let Ok(mut asc) = state.sort_order_asc_checked.lock() {
                *asc = false;
            }
            let _ = app.emit("menu:sort_order_desc", ());
        }
        "ctx:copy_name" => {
            let _ = app.emit("menu:copy_name", ());
        }
        "ctx:copy_full_name" => {
            let _ = app.emit("menu:copy_full_name", ());
        }
        "ctx:copy_files" => {
            let _ = app.emit("menu:copy_files", ());
        }
        "ctx:cut_files" => {
            let _ = app.emit("menu:cut_files", ());
        }
        "ctx:paste_files" => {
            let _ = app.emit("menu:paste_files", ());
        }
        "ctx:reveal_in_file_browser" => {
            let _ = app.emit("menu:reveal_in_file_browser", ());
        }
        "menu:get_info" | "ctx:get_info" => {
            let _ = app.emit("menu:get_info", ());
        }
        "menu:open_selected" | "ctx:open_selected" => {
            let _ = app.emit("menu:open_selected", ());
        }
        "menu:trash_selected" | "ctx:trash_selected" => {
            let _ = app.emit("menu:trash_selected", ());
        }
        "menu:delete_selected_permanently" | "ctx:delete_selected_permanently" => {
            let _ = app.emit("menu:delete_selected_permanently", ());
        }
        "ctx:calculate_total_size" => {
            let _ = app.emit("menu:calculate_total_size", ());
        }
        "ctx:rename" => {
            let _ = app.emit("menu:rename", ());
        }
        "ctx:compress_to_zip" => {
            let _ = app.emit("menu:compress_to_zip", ());
        }
        "ctx:extract_to_folder" => {
            let _ = app.emit("menu:extract_to_folder", ());
        }
        "ctx:reveal_symlink" => {
            let _ = app.emit("menu:reveal_symlink", ());
        }
        "menu:folders_first" => {
            // Toggle and emit new value
            let state: tauri::State<crate::state::MenuState<R>> = app.state();
            let new_checked = {
                let mut checked_guard = state
                    .folders_first_checked
                    .lock()
                    .expect("lock menu checked state");
                *checked_guard = !*checked_guard;
                *checked_guard
            };
            if let Ok(item_guard) = state.folders_first_item.lock() {
                if let Some(ref item) = *item_guard {
                    let _ = item.set_checked(new_checked);
                }
            }
            let _ = app.emit("menu:folders_first", new_checked);
        }
        "menu:reset_folder_defaults" => {
            let _ = app.emit("menu:reset_folder_defaults", ());
        }
        "menu:clear_thumbnail_cache" => {
            let _ = app.emit("menu:clear_thumbnail_cache", ());
        }
        _ => {}
    }
}
