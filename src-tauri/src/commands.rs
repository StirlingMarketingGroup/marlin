use base64::Engine as _;
use chrono::{DateTime, Utc};
use dirs;
use git2::{BranchType, ErrorCode as GitErrorCode, Oid, Repository, Status, StatusOptions};
use log::{info, warn};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};
#[cfg(target_os = "linux")]
use std::env;
use std::ffi::OsStr;
#[cfg(any(target_os = "windows", target_os = "linux"))]
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Seek};
use std::path::Path;
use std::path::PathBuf;
use std::process::Command as OsCommand;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager};
use tokio::process::Command as TokioCommand;
use tokio::sync::OnceCell;
use tokio::time::sleep;
use url::Url;
use urlencoding::encode;
use uuid::Uuid;
use walkdir::WalkDir;

#[cfg(target_family = "unix")]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use crate::fs_utils::{
    self, allocate_unique_path, delete_file_or_directory, expand_path, path_taken,
    read_directory_streaming, resolve_symlink_parent, DiskUsage, FileItem, SymlinkResolution,
};
use crate::fs_watcher;
use crate::locations::gdrive::provider::{
    download_file_to_temp, extract_gdrive_zip, fetch_url_with_auth, get_file_id_by_path,
    get_folder_id_by_path, name_exists_in_folder, resolve_file_id_to_path, resolve_folder_id,
    upload_file_to_gdrive,
};
use crate::locations::gdrive::url_parser::{is_google_drive_url, parse_google_drive_url};
use crate::locations::gdrive::{
    add_google_account as add_gdrive_account, get_google_accounts as get_gdrive_accounts,
    remove_google_account as remove_gdrive_account, GoogleAccountInfo,
};
use crate::locations::{
    not_a_folder, resolve_location, Location, LocationCapabilities, LocationInput, LocationSummary,
};
#[cfg(target_os = "macos")]
use crate::macos_security;
#[cfg(target_os = "macos")]
use crate::state::MacTrashUndoItem;
use crate::state::{
    DirectoryStreamHandle, DirectoryStreamState, FolderSizeState, FolderSizeTaskHandle,
    TrashUndoRecord, TrashUndoState,
};
use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use tar::Archive as TarArchive;
#[cfg(not(target_os = "windows"))]
use unrar::{
    error::{Code as RarCode, UnrarError},
    Archive as RarArchive, VolumeInfo,
};
use xz2::read::XzDecoder;
use zip::{ZipArchive, ZipWriter};
use zstd::stream::read::Decoder as ZstdDecoder;

#[cfg(any(target_os = "windows", target_os = "linux"))]
use trash::os_limited;

#[cfg(target_os = "macos")]
use objc2::class;
#[cfg(target_os = "macos")]
use objc2::msg_send;
#[cfg(target_os = "macos")]
use objc2::rc::autoreleasepool;
#[cfg(target_os = "macos")]
use objc2::runtime::{AnyObject, Bool};
#[cfg(target_os = "macos")]
use objc2_foundation::NSString;
#[cfg(target_os = "macos")]
use std::ffi::CStr;
#[cfg(target_os = "macos")]
use std::os::raw::c_char;

const FOLDER_SIZE_EVENT: &str = "folder-size-progress";
const FOLDER_SIZE_INIT_EVENT: &str = "folder-size:init";
const FOLDER_SIZE_WINDOW_LABEL: &str = "folder-size";
const ARCHIVE_PROGRESS_EVENT: &str = "archive-progress:init";
const ARCHIVE_PROGRESS_UPDATE_EVENT: &str = "archive-progress:update";
const ARCHIVE_PROGRESS_WINDOW_LABEL: &str = "archive-progress";
const COMPRESS_PROGRESS_INIT_EVENT: &str = "compress-progress:init";
const COMPRESS_PROGRESS_UPDATE_EVENT: &str = "compress-progress:update";
const COMPRESS_PROGRESS_WINDOW_LABEL: &str = "compress-progress";

// Error codes for structured error handling
// These constants define the API contract with the frontend
pub mod error_codes {
    pub const ENOENT: &str = "ENOENT"; // Path does not exist
    pub const ENOTDIR: &str = "ENOTDIR"; // Path is not a directory
    pub const EPERM: &str = "EPERM"; // Permission denied / Operation not permitted
    pub const EOPEN: &str = "EOPEN"; // Failed to launch file browser
}

/// Format an error with a code prefix for structured error handling
/// Format: "[CODE] Human readable message"
pub(crate) fn format_error(code: &str, message: &str) -> String {
    format!("[{code}] {message}")
}
// Always emit progress updates - even small batches of large files benefit from progress indication
const COMPRESS_PROGRESS_ENTRY_THRESHOLD: usize = 0;
const DELETE_PROGRESS_EVENT: &str = "delete-progress:init";
const DELETE_PROGRESS_UPDATE_EVENT: &str = "delete-progress:update";
const DELETE_PROGRESS_WINDOW_LABEL: &str = "delete-progress";
const CLIPBOARD_PROGRESS_EVENT: &str = "clipboard-progress:init";
const CLIPBOARD_PROGRESS_UPDATE_EVENT: &str = "clipboard-progress:update";
const CLIPBOARD_PROGRESS_WINDOW_LABEL: &str = "clipboard-progress";
const SMB_CONNECT_INIT_EVENT: &str = "smb-connect:init";
const SFTP_CONNECT_INIT_EVENT: &str = "sftp-connect:init";
const PINNED_DIRECTORIES_CHANGED_EVENT: &str = "pinned-directories:changed";
const SMB_CONNECT_WINDOW_LABEL: &str = "smb-connect";
const SFTP_CONNECT_WINDOW_LABEL: &str = "sftp-connect";
const PERMISSIONS_WINDOW_LABEL: &str = "permissions";
const PREFERENCES_WINDOW_LABEL: &str = "preferences";
const CONFLICT_INIT_EVENT: &str = "conflict:init";
const CONFLICT_WINDOW_LABEL: &str = "conflict-dialog";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryListingResponse {
    pub location: LocationSummary,
    pub capabilities: LocationCapabilities,
    pub entries: Vec<FileItem>,
}

/// Generic queue for window payloads that handles the ready/pending pattern.
struct WindowPayloadQueue<T: Clone + Serialize> {
    ready: AtomicBool,
    pending: Mutex<Option<T>>,
    window_label: &'static str,
    event_name: &'static str,
}

impl<T: Clone + Serialize> WindowPayloadQueue<T> {
    const fn new(window_label: &'static str, event_name: &'static str) -> Self {
        Self {
            ready: AtomicBool::new(false),
            pending: Mutex::new(None),
            window_label,
            event_name,
        }
    }

    fn queue(&self, app: &AppHandle, payload: T) {
        {
            let mut pending = self.pending.lock().expect("Failed to lock pending payload");
            *pending = Some(payload);
        }
        self.try_emit(app);
    }

    fn try_emit(&self, app: &AppHandle) {
        if !self.ready.load(Ordering::SeqCst) {
            return;
        }

        let payload_opt = {
            let mut pending = self.pending.lock().expect("Failed to lock pending payload");
            pending.take()
        };

        if let Some(payload) = payload_opt {
            let mut should_requeue = true;
            if let Some(window) = app.get_webview_window(self.window_label) {
                if let Err(err) = window.emit(self.event_name, &payload) {
                    warn!("Failed to emit {} payload: {err}", self.event_name);
                } else {
                    should_requeue = false;
                }
            } else {
                warn!(
                    "Window '{}' not available for payload emission",
                    self.window_label
                );
            }

            if should_requeue {
                let mut pending = self
                    .pending
                    .lock()
                    .expect("Failed to relock pending payload");
                *pending = Some(payload);
            }
        }
    }

    fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn clear_pending(&self) {
        let mut pending = self.pending.lock().expect("Failed to lock pending payload");
        *pending = None;
    }
}

/// The sign-in request a connect window shows, and the caller waiting for it. A request ends
/// once: with the address the user connected to, or with nothing when the window closes or a
/// newer request takes the window. Its ID goes to the window with the request and comes back
/// with the address, so a late answer to a replaced request cannot end the newer one.
struct ConnectWindowRequest {
    next_id: AtomicU64,
    current: Mutex<Option<(u64, tokio::sync::oneshot::Sender<String>)>>,
}

impl ConnectWindowRequest {
    const fn new() -> Self {
        Self {
            next_id: AtomicU64::new(0),
            current: Mutex::new(None),
        }
    }

    /// Shows a new request in the connect window that `queue` feeds, built by `build` when it is
    /// not open, and waits for the request to end.
    async fn ask<T: Clone + Serialize>(
        &'static self,
        app: &AppHandle,
        queue: &WindowPayloadQueue<T>,
        build: impl FnOnce() -> Result<tauri::WebviewWindow, String>,
        payload: impl FnOnce(u64) -> T,
    ) -> Result<Option<String>, String> {
        let (id, answer) = self.start();
        if let Some(existing) = app.get_webview_window(queue.window_label) {
            queue.queue(app, payload(id));
            let _ = existing.show();
            let _ = existing.set_focus();
        } else {
            queue.set_ready(false);
            let window = build()?;
            // Every close ends the request: a button, the system, or quitting.
            window.on_window_event(move |event| {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    self.close();
                }
            });
            queue.queue(app, payload(id));
        }
        Ok(answer.await.ok())
    }

    fn start(&self) -> (u64, tokio::sync::oneshot::Receiver<String>) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut current = self
            .current
            .lock()
            .expect("Failed to lock connect request");
        // Dropping the old sender ends that request: its receiver gets `Err`.
        *current = Some((id, sender));
        (id, receiver)
    }

    fn connect(&self, id: u64, address: String) {
        let mut current = self
            .current
            .lock()
            .expect("Failed to lock connect request");
        if let Some((_, sender)) = current.take_if(|(stored, _)| *stored == id) {
            // The caller is gone when the send fails.
            let _ = sender.send(address);
        }
    }

    fn close(&self) {
        // Dropping the sender ends the request with nothing.
        self.current
            .lock()
            .expect("Failed to lock connect request")
            .take();
    }
}

static FOLDER_SIZE_QUEUE: Lazy<WindowPayloadQueue<FolderSizeInitPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(FOLDER_SIZE_WINDOW_LABEL, FOLDER_SIZE_INIT_EVENT));
static ARCHIVE_PROGRESS_QUEUE: Lazy<WindowPayloadQueue<ArchiveProgressPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(ARCHIVE_PROGRESS_WINDOW_LABEL, ARCHIVE_PROGRESS_EVENT));
static COMPRESS_PROGRESS_QUEUE: Lazy<WindowPayloadQueue<CompressProgressPayload>> =
    Lazy::new(|| {
        WindowPayloadQueue::new(COMPRESS_PROGRESS_WINDOW_LABEL, COMPRESS_PROGRESS_INIT_EVENT)
    });
static DELETE_PROGRESS_QUEUE: Lazy<WindowPayloadQueue<DeleteProgressPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(DELETE_PROGRESS_WINDOW_LABEL, DELETE_PROGRESS_EVENT));
static CLIPBOARD_PROGRESS_QUEUE: Lazy<WindowPayloadQueue<ClipboardProgressPayload>> =
    Lazy::new(|| {
        WindowPayloadQueue::new(CLIPBOARD_PROGRESS_WINDOW_LABEL, CLIPBOARD_PROGRESS_EVENT)
    });
static SMB_CONNECT_QUEUE: Lazy<WindowPayloadQueue<SmbConnectInitPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(SMB_CONNECT_WINDOW_LABEL, SMB_CONNECT_INIT_EVENT));
static SFTP_CONNECT_QUEUE: Lazy<WindowPayloadQueue<SftpConnectInitPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(SFTP_CONNECT_WINDOW_LABEL, SFTP_CONNECT_INIT_EVENT));
static SMB_CONNECT_REQUEST: ConnectWindowRequest = ConnectWindowRequest::new();
static SFTP_CONNECT_REQUEST: ConnectWindowRequest = ConnectWindowRequest::new();
static CONFLICT_QUEUE: Lazy<WindowPayloadQueue<ConflictPayload>> =
    Lazy::new(|| WindowPayloadQueue::new(CONFLICT_WINDOW_LABEL, CONFLICT_INIT_EVENT));
static CONFLICT_SENDER: Lazy<
    std::sync::Mutex<Option<tokio::sync::oneshot::Sender<ConflictResolution>>>,
> = Lazy::new(|| std::sync::Mutex::new(None));
/// Stores the last conflict payload for re-delivery when React StrictMode
/// remounts the conflict window component (mount→unmount→remount in dev).
static CONFLICT_PENDING_PAYLOAD: Lazy<std::sync::Mutex<Option<ConflictPayload>>> =
    Lazy::new(|| std::sync::Mutex::new(None));

const FOLDER_SIZE_WINDOW_READY_POLL_INTERVAL: Duration = Duration::from_millis(25);
const FOLDER_SIZE_WINDOW_READY_POLL_ATTEMPTS: u32 = 40;
const FOLDER_SIZE_WINDOW_READY_STABILIZE_DELAY: Duration = Duration::from_millis(25);

fn emit_delete_progress_update(app: &AppHandle, payload: DeleteProgressUpdatePayload) {
    if let Err(err) = app.emit(DELETE_PROGRESS_UPDATE_EVENT, payload) {
        warn!("Failed to emit delete progress update: {err}");
    }
}

fn emit_clipboard_progress_update(app: &AppHandle, payload: ClipboardProgressUpdatePayload) {
    if let Err(err) = app.emit(CLIPBOARD_PROGRESS_UPDATE_EVENT, payload) {
        warn!("Failed to emit clipboard progress update: {err}");
    }
}

fn emit_compress_progress_update(app: &AppHandle, payload: CompressProgressPayload) {
    if let Err(err) = app.emit(COMPRESS_PROGRESS_UPDATE_EVENT, payload) {
        warn!("Failed to emit compress progress update: {err}");
    }
}

/// A local path with `/` between its parts. A backslash separates only on Windows; elsewhere it
/// is part of a name.
fn with_slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

#[cfg_attr(not(any(target_os = "windows", target_os = "linux")), allow(dead_code))]
fn normalize_path_for_compare(path: &Path) -> String {
    let mut value = with_slashes(&path.to_string_lossy());
    while value.ends_with('/') && value.len() > 1 {
        value.pop();
    }
    #[cfg(target_os = "windows")]
    {
        value = value.to_lowercase();
    }
    value
}

fn cleanup_trash_undo_records(state: &TrashUndoState) {
    const TTL: Duration = Duration::from_secs(300);
    const MAX_RECORDS: usize = 10;

    let now = Instant::now();
    if let Ok(mut records) = state.records.lock() {
        records.retain(|_, record| now.saturating_duration_since(record.created_at) <= TTL);

        if records.len() > MAX_RECORDS {
            let mut entries: Vec<(String, Instant)> = records
                .iter()
                .map(|(id, record)| (id.clone(), record.created_at))
                .collect();
            entries.sort_by_key(|(_, created)| *created);
            let excess = records.len() - MAX_RECORDS;
            for (id, _) in entries.into_iter().take(excess) {
                records.remove(&id);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn nsstring_to_string(ns_string: *mut AnyObject) -> Option<String> {
    if ns_string.is_null() {
        return None;
    }

    unsafe {
        let raw: *const c_char = msg_send![ns_string, UTF8String];
        if raw.is_null() {
            None
        } else {
            Some(CStr::from_ptr(raw).to_string_lossy().into_owned())
        }
    }
}

#[cfg(target_os = "macos")]
fn nserror_to_string(error: *mut AnyObject) -> Option<String> {
    if error.is_null() {
        return None;
    }

    unsafe {
        let description: *mut AnyObject = msg_send![error, localizedDescription];
        nsstring_to_string(description)
    }
}

#[cfg(target_os = "macos")]
fn nsurl_path(url: *mut AnyObject) -> Option<String> {
    if url.is_null() {
        return None;
    }

    unsafe {
        let path: *mut AnyObject = msg_send![url, path];
        nsstring_to_string(path)
    }
}

#[cfg(target_os = "macos")]
fn macos_trash_items(paths: &[PathBuf]) -> Result<Vec<MacTrashUndoItem>, String> {
    use std::path::Path;

    autoreleasepool(|_| unsafe {
        let file_manager: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];

        if file_manager.is_null() {
            return Err("Failed to acquire NSFileManager".to_string());
        }

        let mut records = Vec::with_capacity(paths.len());

        for path in paths {
            let original_path_str = path.to_string_lossy().to_string();

            let _scope_guard = macos_security::retain_access(path)?;

            let ns_path = NSString::from_str(&original_path_str);
            let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*ns_path];
            if url.is_null() {
                return Err(format!(
                    "Failed to create NSURL for path: {}",
                    original_path_str
                ));
            }

            let mut resulting_url: *mut AnyObject = std::ptr::null_mut();
            let mut error: *mut AnyObject = std::ptr::null_mut();

            let success: Bool = msg_send![
                file_manager,
                trashItemAtURL: url,
                resultingItemURL: &mut resulting_url,
                error: &mut error
            ];

            if success.is_false() {
                let message = nserror_to_string(error)
                    .unwrap_or_else(|| "Operation not permitted".to_string());
                return Err(format!(
                    "Failed to move {} to Trash: {}",
                    original_path_str, message
                ));
            }

            let trashed_path = nsurl_path(resulting_url)
                .ok_or_else(|| String::from("Failed to resolve trash destination path"))?;

            let trashed_path_buf = Path::new(&trashed_path).to_path_buf();
            macos_security::persist_bookmark(&trashed_path_buf, "trashing item");

            records.push(MacTrashUndoItem {
                trashed_path,
                original_path: original_path_str,
            });
        }

        Ok(records)
    })
}

#[cfg(target_os = "macos")]
fn macos_restore_items(items: &[MacTrashUndoItem]) -> Result<(), String> {
    use std::path::Path;

    autoreleasepool(|_| unsafe {
        let file_manager: *mut AnyObject = msg_send![class!(NSFileManager), defaultManager];

        if file_manager.is_null() {
            return Err("Failed to acquire NSFileManager".to_string());
        }

        for item in items {
            let from_path = Path::new(&item.trashed_path);
            let to_path = Path::new(&item.original_path);

            let parent = to_path.parent().ok_or_else(|| {
                format!(
                    "Cannot restore {} because original parent directory could not be determined",
                    item.original_path
                )
            })?;

            if !parent.exists() {
                return Err(format!(
                    "Cannot restore {}; destination folder no longer exists",
                    item.original_path
                ));
            }

            if to_path.exists() {
                return Err(format!(
                    "Cannot restore {}; an item already exists at that location",
                    item.original_path
                ));
            }

            let _from_scope = macos_security::retain_access(from_path)?;
            let _to_scope = macos_security::retain_access(parent)?;

            let from_ns = NSString::from_str(&item.trashed_path);
            let from_url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*from_ns];
            if from_url.is_null() {
                return Err(format!(
                    "Failed to create NSURL for trashed path: {}",
                    item.trashed_path
                ));
            }

            let to_ns = NSString::from_str(&item.original_path);
            let to_url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: &*to_ns];
            if to_url.is_null() {
                return Err(format!(
                    "Failed to create NSURL for original path: {}",
                    item.original_path
                ));
            }

            let mut error: *mut AnyObject = std::ptr::null_mut();
            let success: Bool = msg_send![
                file_manager,
                moveItemAtURL: from_url,
                toURL: to_url,
                error: &mut error
            ];

            if success.is_false() {
                let message = nserror_to_string(error)
                    .unwrap_or_else(|| "Operation not permitted".to_string());
                return Err(format!(
                    "Failed to restore {} from Trash: {}",
                    item.original_path, message
                ));
            }

            macos_security::persist_bookmark(to_path, "restoring item from trash");
        }

        Ok(())
    })
}

fn schedule_folder_size_auto_start(app: &AppHandle, request_id: String, paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        // Wait for the window to report readiness so we don't emit progress events
        // before its listeners are attached.
        for _ in 0..FOLDER_SIZE_WINDOW_READY_POLL_ATTEMPTS {
            if FOLDER_SIZE_QUEUE.is_ready() {
                break;
            }
            sleep(FOLDER_SIZE_WINDOW_READY_POLL_INTERVAL).await;
        }

        // Allow a small buffer for the renderer to process the init payload.
        sleep(FOLDER_SIZE_WINDOW_READY_STABILIZE_DELAY).await;

        let state = app_handle.state::<FolderSizeState>();
        if let Err(err) =
            calculate_folder_size(app_handle.clone(), state, request_id.clone(), paths).await
        {
            warn!(
                "Auto-start folder size calculation failed for {}: {}",
                request_id, err
            );
            emit_folder_size_event(
                &app_handle,
                &request_id,
                0,
                0,
                0,
                None,
                true,
                false,
                Some(format!("Failed to start folder size calculation: {}", err)),
            );
        }
    });
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderSizeTargetPayload {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub is_directory: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FolderSizeInitPayload {
    request_id: String,
    targets: Vec<FolderSizeTargetPayload>,
    auto_start: bool,
    initial_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveProgressPayload {
    file_name: String,
    destination_dir: String,
    format: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchiveProgressUpdatePayload {
    archive_name: String,
    entry_name: Option<String>,
    format: String,
    finished: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompressProgressPayload {
    archive_name: String,
    entry_name: Option<String>,
    completed: usize,
    total: usize,
    finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipboardProgressPayload {
    operation: String,
    destination: String,
    total_items: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipboardProgressUpdatePayload {
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_item: Option<String>,
    completed: usize,
    total: usize,
    finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SmbConnectInitPayload {
    initial_hostname: Option<String>,
    request_id: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SftpConnectInitPayload {
    initial_hostname: Option<String>,
    initial_port: Option<u16>,
    initial_username: Option<String>,
    request_id: u64,
}

// --- Conflict Resolution Types ---

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictFileInfo {
    name: String,
    path: String,
    size: u64,
    modified: String,
    is_directory: bool,
    extension: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConflictPayload {
    conflict_id: String,
    source: ConflictFileInfo,
    destination: ConflictFileInfo,
    conflict_index: usize,
    remaining_items: usize,
    operation: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ConflictAction {
    Replace,
    Skip,
    KeepBoth,
    Rename,
    Merge,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictResolution {
    #[allow(dead_code)]
    conflict_id: String,
    action: ConflictAction,
    custom_name: Option<String>,
    apply_to_all: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteItemPayload {
    path: String,
    name: String,
    #[serde(default)]
    is_directory: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteProgressPayload {
    request_id: String,
    total_items: usize,
    items: Vec<DeleteItemPayload>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteProgressUpdatePayload {
    request_id: String,
    current_path: Option<String>,
    completed: usize,
    total: usize,
    finished: bool,
    error: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct FolderSizeProgressPayload {
    request_id: String,
    total_bytes: u64,
    total_apparent_bytes: u64,
    total_items: u64,
    current_path: Option<String>,
    finished: bool,
    cancelled: bool,
    error: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DiskUsageResponse {
    pub path: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExtractArchiveResponse {
    pub folder_path: String,
    pub format: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CompressToZipResponse {
    pub path: String,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TrashPathsResponse {
    trashed: Vec<String>,
    undo_token: Option<String>,
    no_trash: Option<NoTrash>,
}

/// Why Move to Trash left the items where they are. Move to Trash then asks whether to delete them in place; an undo of a copy says why and leaves the copies.
#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum NoTrash {
    /// macOS refused to move the items to the Trash.
    #[cfg(target_os = "macos")]
    Refused,
    /// The items are on a network or FUSE filesystem. Marlin never makes a trash folder there, as Finder never does on a network volume, so a delete is final.
    Remote,
    /// The items are in a Google Drive mount, where a delete moves each item to the Google Drive trash.
    GoogleDrive,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UndoTrashResponse {
    restored: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct DeletePathsResponse {
    deleted: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusResponse {
    pub repository_root: String,
    pub branch: Option<String>,
    pub detached: bool,
    pub ahead: u32,
    pub behind: u32,
    pub dirty: bool,
    pub has_untracked: bool,
    pub remote_url: Option<String>,
    pub remote_branch_url: Option<String>,
}

#[derive(Debug, Default)]
struct BranchState {
    name: Option<String>,
    detached: bool,
    head_oid: Option<Oid>,
    ahead: u32,
    behind: u32,
    remote_url: Option<String>,
    remote_branch: Option<String>,
}

/// The web page of a Git remote, without the credentials, query, or fragment of its URL.
/// `None` when the URL names no host or no repository.
fn normalize_remote_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    // Expand the SSH shorthand `git@host:path` before parsing.
    let url = match trimmed
        .strip_prefix("git@")
        .and_then(|rest| rest.split_once(':'))
    {
        Some((host, path)) => format!("ssh://{host}/{path}"),
        None => trimmed.to_string(),
    };
    // For `https:///user/repo`, the parser would take `user` as the host.
    if url.split_once("://")?.1.starts_with('/') {
        return None;
    }

    let parsed = Url::parse(&url).ok()?;
    let (scheme, port) = match parsed.scheme() {
        scheme @ ("http" | "https") => (scheme, parsed.port()),
        // An SSH or Git port does not serve the web page.
        "ssh" | "git" => ("https", None),
        _ => return None,
    };
    let host = parsed.host_str()?;
    let port = port.map(|port| format!(":{port}")).unwrap_or_default();
    let path = parsed
        .path()
        .trim_matches('/')
        .trim_end_matches(".git")
        .trim_end_matches('/');
    if path.is_empty() {
        return None;
    }

    // An SSH host can hold characters that a web host cannot, so check the result too.
    Url::parse(&format!("{scheme}://{host}{port}/{path}"))
        .ok()
        .map(String::from)
}

/// A branch can track a differently named branch, or a tag with no branch page.
fn upstream_destination(repo: &Repository, local_ref: &str) -> Option<(String, Option<String>)> {
    // The branch's config names both, so this works before the first fetch too.
    let remote_name = repo.branch_upstream_remote(local_ref).ok()?;
    let merge = repo.branch_upstream_merge(local_ref).ok()?;
    let remote_name = remote_name.as_str().ok()?;
    // Git also accepts a URL in place of a remote's name.
    let remote = repo
        .find_remote(remote_name)
        .or_else(|_| repo.remote_anonymous(remote_name))
        .ok()?;
    let url = normalize_remote_url(remote.url().ok()?)?;
    let branch = merge.as_str().ok()?.strip_prefix("refs/heads/");
    Some((url, branch.map(str::to_string)))
}

fn fallback_remote_url(repo: &Repository) -> Option<String> {
    if let Ok(remote) = repo.find_remote("origin") {
        if let Ok(url) = remote.url() {
            if let Some(normalized) = normalize_remote_url(url) {
                return Some(normalized);
            }
        }
    }

    if let Ok(remotes) = repo.remotes() {
        for name in remotes.iter().filter_map(Result::ok) {
            if let Ok(remote) = repo.find_remote(name) {
                if let Ok(url) = remote.url() {
                    if let Some(normalized) = normalize_remote_url(url) {
                        return Some(normalized);
                    }
                }
            }
        }
    }

    None
}

fn resolve_branch_state(repo: &Repository) -> BranchState {
    let mut state = BranchState::default();

    let local_ref = match repo.head() {
        Ok(head) => {
            state.name = head.shorthand().ok().map(str::to_string);
            state.detached = !head.is_branch();
            state.head_oid = head
                .target()
                .or_else(|| head.peel_to_commit().ok().map(|commit| commit.id()));
            head.name().ok().map(str::to_string)
        }
        // Before the first commit, HEAD names a branch that does not exist yet.
        Err(err) if err.code() == GitErrorCode::UnbornBranch => {
            let local_ref = repo
                .find_reference("HEAD")
                .ok()
                .and_then(|head| head.symbolic_target().ok().flatten().map(str::to_string));
            state.name = local_ref
                .as_deref()
                .and_then(|name| name.strip_prefix("refs/heads/"))
                .map(str::to_string);
            local_ref
        }
        Err(_) => {
            state.detached = true;
            return state;
        }
    };

    if !state.detached {
        if let Some(short_name) = state.name.as_deref() {
            if let Ok(local_branch) = repo.find_branch(short_name, BranchType::Local) {
                if let Ok(upstream_branch) = local_branch.upstream() {
                    if let (Some(local_oid), Some(upstream_oid)) =
                        (local_branch.get().target(), upstream_branch.get().target())
                    {
                        if let Ok((ahead, behind)) =
                            repo.graph_ahead_behind(local_oid, upstream_oid)
                        {
                            state.ahead = ahead as u32;
                            state.behind = behind as u32;
                        }
                    }
                }
            }
        }
    }

    match local_ref.and_then(|local_ref| upstream_destination(repo, &local_ref)) {
        Some((url, branch)) => {
            state.remote_url = Some(url);
            state.remote_branch = branch;
        }
        None => {
            state.remote_url = fallback_remote_url(repo);
            state.remote_branch = state.name.clone();
        }
    }

    state
}

fn build_remote_branch_url(
    remote: &str,
    branch: Option<&str>,
    detached: bool,
    head_oid: Option<Oid>,
) -> Option<String> {
    let parsed = Url::parse(remote).ok()?;
    let host = parsed.host_str()?.to_lowercase();
    let base = remote.trim_end_matches('/');

    if detached {
        let sha = head_oid?.to_string();
        if host.contains("github") {
            return Some(format!("{}/commit/{}", base, sha));
        }
        if host.contains("gitlab") {
            return Some(format!("{}/-/commit/{}", base, sha));
        }
        if host.contains("bitbucket") {
            return Some(format!("{}/commits/{}", base, sha));
        }
        return Some(format!("{}/commit/{}", base, sha));
    }

    let branch = branch?;
    let encoded = encode(branch).into_owned();

    if host.contains("github") {
        return Some(format!("{}/tree/{}", base, encoded));
    }
    if host.contains("gitlab") {
        return Some(format!("{}/-/tree/{}", base, encoded));
    }
    if host.contains("bitbucket") {
        return Some(format!("{}/branch/{}", base, encoded));
    }

    None
}

fn compute_git_status(path: &Path) -> Result<Option<GitStatusResponse>, String> {
    let repo = match Repository::discover(path) {
        Ok(repo) => repo,
        Err(err) => {
            if err.code() == GitErrorCode::NotFound {
                return Ok(None);
            }
            return Err(format!("Failed to open Git repository: {err}"));
        }
    };

    let workdir = match repo.workdir() {
        Some(path) => path,
        None => {
            // Bare repositories have no working directory; surface as unsupported for now.
            return Ok(None);
        }
    };

    let repository_root = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf())
        .to_string_lossy()
        .to_string();

    let BranchState {
        name: branch_name,
        detached,
        head_oid,
        ahead,
        behind,
        remote_url,
        remote_branch,
    } = resolve_branch_state(&repo);

    let mut status_options = StatusOptions::new();
    status_options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true)
        // Browsing a folder must not write refreshed file times to the Git index.
        .update_index(false);

    let statuses = repo
        .statuses(Some(&mut status_options))
        .map_err(|err| format!("Failed to compute repository status: {err}"))?;

    let mut dirty = false;
    let mut has_untracked = false;

    for entry in statuses.iter() {
        let status = entry.status();
        if !status.is_empty() {
            dirty = true;
        }
        if status.contains(Status::WT_NEW) {
            has_untracked = true;
        }
        if dirty && has_untracked {
            break;
        }
    }

    let remote_branch_url = remote_url.as_ref().and_then(|remote| {
        build_remote_branch_url(remote, remote_branch.as_deref(), detached, head_oid)
    });

    Ok(Some(GitStatusResponse {
        repository_root,
        branch: branch_name,
        detached,
        ahead,
        behind,
        dirty,
        has_untracked,
        remote_url,
        remote_branch_url,
    }))
}

fn emit_folder_size_event(
    app: &AppHandle,
    request_id: &str,
    total_bytes: u64,
    total_apparent_bytes: u64,
    total_items: u64,
    current_path: Option<String>,
    finished: bool,
    cancelled: bool,
    error: Option<String>,
) {
    let payload = FolderSizeProgressPayload {
        request_id: request_id.to_string(),
        total_bytes,
        total_apparent_bytes,
        total_items,
        current_path,
        finished,
        cancelled,
        error,
    };
    if let Err(err) = app.emit(FOLDER_SIZE_EVENT, payload) {
        warn!("Failed to emit folder size progress event: {err}");
    }
}

const FOLDER_SIZE_EMIT_INTERVAL: Duration = Duration::from_millis(150);
const FOLDER_SIZE_EMIT_STEP: u64 = 256;

struct ProgressReporter<'a> {
    app: &'a AppHandle,
    request_id: &'a str,
    last_emit: Instant,
    items_since_emit: u64,
    total_bytes: u64,
    total_apparent_bytes: u64,
    total_items: u64,
}

impl<'a> ProgressReporter<'a> {
    fn new(app: &'a AppHandle, request_id: &'a str) -> Self {
        let mut reporter = Self {
            app,
            request_id,
            last_emit: Instant::now(),
            items_since_emit: 0,
            total_bytes: 0,
            total_apparent_bytes: 0,
            total_items: 0,
        };
        reporter.emit_internal(None, false, false, None);
        reporter
    }

    fn add_file(
        &mut self,
        metadata: &fs::Metadata,
        seen_inodes: &mut HashSet<(u64, u64)>,
        current_path: Option<&Path>,
    ) {
        self.total_apparent_bytes = self.total_apparent_bytes.saturating_add(metadata.len());
        let should_add_physical = match file_identity(metadata) {
            Some(identity) => seen_inodes.insert(identity),
            None => true,
        };
        if should_add_physical {
            self.total_bytes = self
                .total_bytes
                .saturating_add(physical_file_size(metadata));
        }
        self.record_item(current_path);
    }

    fn add_entry(&mut self, current_path: Option<&Path>) {
        self.record_item(current_path);
    }

    fn flush(&mut self, current_path: Option<&Path>) {
        if self.items_since_emit > 0 {
            self.emit_internal(current_path, false, false, None);
        }
    }

    fn emit_error(&mut self, current_path: Option<&Path>, error: impl Into<String>) {
        self.emit_internal(current_path, false, false, Some(error.into()));
    }

    fn finish(&mut self, cancelled: bool) {
        self.emit_internal(None, true, cancelled, None);
    }

    fn totals(&self) -> (u64, u64, u64) {
        (
            self.total_bytes,
            self.total_apparent_bytes,
            self.total_items,
        )
    }

    fn record_item(&mut self, current_path: Option<&Path>) {
        self.total_items = self.total_items.saturating_add(1);
        self.items_since_emit = self.items_since_emit.saturating_add(1);
        if self.items_since_emit >= FOLDER_SIZE_EMIT_STEP
            || self.last_emit.elapsed() >= FOLDER_SIZE_EMIT_INTERVAL
        {
            self.emit_internal(current_path, false, false, None);
        }
    }

    fn emit_internal(
        &mut self,
        current_path: Option<&Path>,
        finished: bool,
        cancelled: bool,
        error: Option<String>,
    ) {
        emit_folder_size_event(
            self.app,
            self.request_id,
            self.total_bytes,
            self.total_apparent_bytes,
            self.total_items,
            current_path.map(|p| p.to_string_lossy().to_string()),
            finished,
            cancelled,
            error,
        );
        self.last_emit = Instant::now();
        self.items_since_emit = 0;
    }
}

#[cfg(target_os = "macos")]
fn persist_bookmark_for_scan(path: &Path) {
    macos_security::persist_bookmark(path, "calculating folder size");
}

#[cfg(not(target_os = "macos"))]
fn persist_bookmark_for_scan(_path: &Path) {}

#[cfg(target_family = "unix")]
fn physical_file_size(metadata: &fs::Metadata) -> u64 {
    metadata.blocks().saturating_mul(512)
}

#[cfg(not(target_family = "unix"))]
fn physical_file_size(metadata: &fs::Metadata) -> u64 {
    metadata.len()
}

#[cfg(target_family = "unix")]
fn file_identity(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(target_family = "unix"))]
fn file_identity(_metadata: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "macos")]
fn should_skip_path(path: &Path) -> bool {
    let path_str = path.to_string_lossy().to_lowercase();

    // Skip obvious network volumes mounted under /Volumes/
    if path.starts_with("/Volumes/") {
        let volume_name = path.strip_prefix("/Volumes/").unwrap_or(path);
        let volume_str = volume_name.to_string_lossy().to_lowercase();

        if volume_str.starts_with("smb")
            || volume_str.starts_with("afp")
            || volume_str.starts_with("nfs")
            || volume_str.contains("server")
            || volume_str.contains("share")
        {
            info!("Skipping network volume: {:?}", path);
            return true;
        }
    }

    // Skip system volumes that are not the main data volume
    if path_str.starts_with("/system/volumes/") && !path_str.starts_with("/system/volumes/data") {
        info!("Skipping system volume: {:?}", path);
        return true;
    }

    false
}

#[cfg(not(target_os = "macos"))]
fn should_skip_path(_path: &Path) -> bool {
    false
}

fn format_walkdir_error(err: &walkdir::Error, fallback_path: &Path) -> String {
    if let Some(io_error) = err.io_error() {
        let path = err.path().unwrap_or(fallback_path);
        format!("{}: {io_error}", path.display())
    } else {
        err.to_string()
    }
}

fn walk_paths_for_size(
    app: &AppHandle,
    request_id: &str,
    roots: &[PathBuf],
    cancel_flag: &Arc<AtomicBool>,
) -> bool {
    let mut reporter = ProgressReporter::new(app, request_id);
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();

    info!(
        "walk_paths_for_size started with {} roots for request {}",
        roots.len(),
        request_id
    );

    for root in roots {
        info!("Processing root path: {:?}", root);

        if should_skip_path(root) {
            continue;
        }

        if cancel_flag.load(Ordering::Relaxed) {
            reporter.finish(true);
            return true;
        }

        #[cfg(target_os = "macos")]
        let _scope_guard = match macos_security::retain_access(root) {
            Ok(guard) => guard,
            Err(initial_err) => {
                warn!(
                    "Failed to reuse security scope for {}: {}. Attempting to refresh bookmark...",
                    root.display(),
                    initial_err
                );

                if let Err(store_err) = macos_security::store_bookmark_if_needed(root) {
                    warn!(
                        "Unable to refresh bookmark for {}: {}",
                        root.display(),
                        store_err
                    );
                    reporter.emit_error(Some(root.as_path()), initial_err);
                    continue;
                }

                match macos_security::retain_access(root) {
                    Ok(guard) => guard,
                    Err(err) => {
                        reporter.emit_error(Some(root.as_path()), err);
                        continue;
                    }
                }
            }
        };

        let symlink_meta = match fs::symlink_metadata(root) {
            Ok(meta) => meta,
            Err(err) => {
                reporter.emit_error(
                    Some(root.as_path()),
                    format!("Failed to access entry: {err}"),
                );
                continue;
            }
        };

        let is_symlink = symlink_meta.file_type().is_symlink();
        let mut target_metadata: Option<fs::Metadata> = None;

        if is_symlink {
            match fs::metadata(root) {
                Ok(meta) => {
                    target_metadata = Some(meta);
                    if let Ok(resolved) = fs::canonicalize(root) {
                        if should_skip_path(&resolved) {
                            info!("Skipping symlink target path: {:?}", resolved);
                            continue;
                        }
                    }
                }
                Err(err) => {
                    warn!("Failed to resolve symlink target for {:?}: {}", root, err);
                    reporter.add_entry(Some(root.as_path()));
                    persist_bookmark_for_scan(root);
                    continue;
                }
            }
        }

        let metadata = target_metadata.as_ref().unwrap_or(&symlink_meta);

        if metadata.is_file() {
            reporter.add_file(metadata, &mut seen_inodes, Some(root.as_path()));
            persist_bookmark_for_scan(root);
            continue;
        }

        if metadata.is_dir() {
            info!("Starting directory walk for {:?}", root);
            let walker = WalkDir::new(root).follow_links(false).into_iter();
            for entry in walker {
                if cancel_flag.load(Ordering::Relaxed) {
                    reporter.finish(true);
                    return true;
                }

                let entry = match entry {
                    Ok(value) => value,
                    Err(err) => {
                        warn!(
                            "Failed to traverse directory: {}",
                            format_walkdir_error(&err, root)
                        );
                        continue;
                    }
                };

                let entry_path = entry.path();
                if !entry.file_type().is_file() {
                    reporter.add_entry(Some(entry_path));
                    continue;
                }

                let metadata = match fs::symlink_metadata(entry_path) {
                    Ok(meta) => meta,
                    Err(err) => {
                        warn!("Failed to read metadata for {:?}: {err}", entry_path);
                        continue;
                    }
                };

                if metadata.is_file() {
                    reporter.add_file(&metadata, &mut seen_inodes, Some(entry_path));
                } else {
                    reporter.add_entry(Some(entry_path));
                }
            }

            reporter.flush(Some(root.as_path()));
            persist_bookmark_for_scan(root);
            continue;
        }

        if is_symlink {
            reporter.add_entry(Some(root.as_path()));
            persist_bookmark_for_scan(root);
            continue;
        }

        persist_bookmark_for_scan(root);
    }

    let (total_bytes, total_apparent_bytes, total_items) = reporter.totals();
    info!(
        "Folder size calculation completed. Physical bytes: {}, Logical bytes: {}, Total items: {}",
        total_bytes, total_apparent_bytes, total_items
    );
    reporter.finish(false);
    false
}

#[command]
pub fn get_home_directory() -> Result<String, String> {
    dirs::home_dir()
        .map(|path| path.to_string_lossy().to_string())
        .ok_or_else(|| "Could not determine home directory".to_string())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DropOperationInfo {
    pub operation: String,
    pub is_remote: bool,
    pub valid: bool,
    pub reason: Option<String>,
}

const SAME_LOCATION_DROP_REASON: &str = "NO_OP_SAME_LOCATION";

#[command]
pub async fn resolve_drop_operation(
    sources: Vec<String>,
    destination: String,
    modifier_option: bool,
    modifier_cmd: bool,
) -> Result<DropOperationInfo, String> {
    let dest_path_buf = fs_utils::expand_path(&destination)?;
    let dest_path = dest_path_buf.as_path();

    if !dest_path.exists() {
        return Err("Destination path does not exist".to_string());
    }

    // Validation
    let dest_canon = dest_path.canonicalize().ok();

    if let Some(ref d_canon) = dest_canon {
        let mut checked_sources = 0usize;
        let mut all_sources_already_in_destination = true;

        for source in &sources {
            let source_path_buf = match fs_utils::expand_path(source) {
                Ok(p) => p,
                Err(_) => continue,
            };

            if let Ok(s_canon) = source_path_buf.canonicalize() {
                checked_sources += 1;

                // Cannot drop item onto itself
                if s_canon == *d_canon {
                    return Ok(DropOperationInfo {
                        operation: "none".to_string(),
                        is_remote: false,
                        valid: false,
                        reason: Some(SAME_LOCATION_DROP_REASON.to_string()),
                    });
                }

                let source_parent_matches_destination = s_canon
                    .parent()
                    .and_then(|parent| parent.canonicalize().ok())
                    .as_ref()
                    == Some(d_canon);

                if !source_parent_matches_destination {
                    all_sources_already_in_destination = false;
                }

                // Cannot drop folder into itself or descendant
                if source_path_buf.is_dir() && d_canon.starts_with(&s_canon) {
                    return Ok(DropOperationInfo {
                        operation: "none".to_string(),
                        is_remote: false,
                        valid: false,
                        reason: Some("Cannot drop folder into itself".to_string()),
                    });
                }
            }
        }

        if checked_sources > 0 && all_sources_already_in_destination {
            return Ok(DropOperationInfo {
                operation: "none".to_string(),
                is_remote: false,
                valid: false,
                reason: Some(SAME_LOCATION_DROP_REASON.to_string()),
            });
        }
    }

    let dest = fs_utils::get_fs_info(dest_path)?;

    let mut is_source_remote = false;
    let mut different_volume = false;

    for source in &sources {
        let source_path_buf = fs_utils::expand_path(source)?;
        let source_path = source_path_buf.as_path();

        if !source_path.exists() {
            continue;
        }

        let source = fs_utils::get_fs_info(source_path)?;
        if source.is_network_or_fuse {
            is_source_remote = true;
        }

        if source.volume != dest.volume {
            different_volume = true;
        }
    }

    let is_remote = dest.is_network_or_fuse || is_source_remote;

    let operation = if modifier_option {
        "copy"
    } else if modifier_cmd {
        "move"
    } else if is_remote {
        "copy"
    } else if different_volume {
        "copy"
    } else {
        "move"
    };

    Ok(DropOperationInfo {
        operation: operation.to_string(),
        is_remote,
        valid: true,
        reason: None,
    })
}

#[command]
pub fn get_disk_usage(path: String) -> Result<DiskUsageResponse, String> {
    let expanded_path = expand_path(&path)?;
    let path = PathBuf::from(expanded_path);

    if !path.exists() {
        return Err("Path does not exist".to_string());
    }

    let usage: DiskUsage = fs_utils::get_disk_usage(&path)?;
    Ok(DiskUsageResponse {
        path: usage.path.to_string_lossy().to_string(),
        total_bytes: usage.total_bytes,
        available_bytes: usage.available_bytes,
    })
}

#[command]
pub async fn get_git_status(path: String) -> Result<Option<GitStatusResponse>, String> {
    let expanded_path = expand_path(&path)?;
    let path = PathBuf::from(expanded_path);

    if !path.exists() {
        return Err("Path does not exist".to_string());
    }

    tauri::async_runtime::spawn_blocking(move || {
        // `git status` checks every file of the repository, and on a network or FUSE filesystem each check is a call to the remote (#677).
        if !fs_utils::is_on_local_fs(&path) {
            return Ok(None);
        }
        compute_git_status(&path)
    })
    .await
    .map_err(|err| format!("Failed to join Git status task: {err}"))?
}

#[command]
pub async fn read_directory(path: LocationInput) -> Result<DirectoryListingResponse, String> {
    let (provider, location) = resolve_location(path)?;
    let listing = provider.read_directory(&location).await?;
    let capabilities = provider.capabilities(&location);

    Ok(DirectoryListingResponse {
        location: listing.location,
        capabilities,
        entries: listing.entries,
    })
}

/// Event name for directory streaming batches (skeleton files)
const DIRECTORY_BATCH_EVENT: &str = "directory-batch";
/// Event name for file metadata updates (size, dates, etc.)
const METADATA_BATCH_EVENT: &str = "metadata-batch";

/// Response returned when starting a streaming directory read
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamingDirectoryResponse {
    pub session_id: String,
    pub location: LocationSummary,
    pub capabilities: LocationCapabilities,
}

/// Starts reading a local folder. Returns at once with the session info, then sends one
/// "directory-batch" event with the names and one "metadata-batch" event with the metadata.
/// The session_id is provided by the frontend to avoid race conditions - the frontend
/// sets up the session ID in state BEFORE calling this command, ensuring batches
/// arriving via events will be accepted immediately.
#[command]
pub async fn read_directory_streaming_command(
    app: AppHandle,
    state: tauri::State<'_, DirectoryStreamState>,
    path: LocationInput,
    session_id: String,
) -> Result<StreamingDirectoryResponse, String> {
    let (provider, location) = resolve_location(path)?;
    let capabilities = provider.capabilities(&location);

    // Only support file:// locations for streaming for now
    if location.scheme() != "file" {
        return Err("Streaming only supported for local file system".to_string());
    }

    let raw_path = location.to_path_string();
    let expanded_path = expand_path(&raw_path)?;

    if !expanded_path.exists() {
        return Err("Path does not exist".to_string());
    }
    if !expanded_path.is_dir() {
        return Err(not_a_folder(&expanded_path.to_string_lossy()));
    }

    #[cfg(target_os = "macos")]
    let _scope_guard = macos_security::retain_access(&expanded_path)?;

    fs::read_dir(&expanded_path).map_err(|e| format!("Failed to read directory: {}", e))?;

    // Use the session_id provided by the frontend
    let cancel_flag = Arc::new(AtomicBool::new(false));

    // Register the session
    {
        let mut guard = state
            .sessions
            .lock()
            .map_err(|e| format!("Failed to lock sessions: {}", e))?;

        // If there's an existing session with the same ID (unlikely), cancel it
        if let Some(existing) = guard.insert(
            session_id.clone(),
            DirectoryStreamHandle {
                cancel_flag: cancel_flag.clone(),
            },
        ) {
            existing.cancel_flag.store(true, Ordering::SeqCst);
        }
    }

    let location_summary = LocationSummary::new(
        "file",
        location.authority().map(|s| s.to_string()),
        expanded_path.to_string_lossy().to_string(),
        expanded_path.to_string_lossy().to_string(),
    );

    // Clone values for the async task
    let app_for_task = app.clone();
    let session_for_task = session_id.clone();
    let cancel_for_task = cancel_flag;
    let path_for_task = expanded_path;

    // Spawn background task for streaming
    tauri::async_runtime::spawn(async move {
        let session_for_blocking = session_for_task.clone();
        let cancel_for_blocking = cancel_for_task.clone();
        let app_for_batches = app_for_task.clone();
        let app_for_metadata = app_for_task.clone();

        let result = tauri::async_runtime::spawn_blocking(move || {
            read_directory_streaming(
                &path_for_task,
                session_for_blocking,
                cancel_for_blocking,
                |batch| {
                    if let Err(e) = app_for_batches.emit(DIRECTORY_BATCH_EVENT, &batch) {
                        warn!("Failed to emit directory batch: {}", e);
                    }
                },
                |metadata_batch| {
                    if let Err(e) = app_for_metadata.emit(METADATA_BATCH_EVENT, &metadata_batch) {
                        warn!("Failed to emit metadata batch: {}", e);
                    }
                },
            )
        })
        .await;

        if let Err(e) = result {
            warn!("Directory streaming task failed: {}", e);
        }

        // A finished read has nothing left to cancel, and the map would grow with every folder opened.
        if let Ok(mut sessions) = app_for_task.state::<DirectoryStreamState>().sessions.lock() {
            sessions.remove(&session_for_task);
        }
    });

    Ok(StreamingDirectoryResponse {
        session_id,
        location: location_summary,
        capabilities,
    })
}

#[command]
pub fn authorize_folder_access(path: String) -> Result<(), String> {
    let path_buf = expand_path(&path)?;

    if !path_buf.exists() {
        return Err("Path does not exist".to_string());
    }

    if !path_buf.is_dir() {
        return Err("Path is not a directory".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        macos_security::store_bookmark_if_needed(&path_buf)?;
        let _scope_guard = macos_security::retain_access(&path_buf)?;
        fs::read_dir(&path_buf).map_err(|e| format!("Failed to read directory: {}", e))?;
    }

    #[cfg(not(target_os = "macos"))]
    fs::read_dir(&path_buf).map_err(|e| format!("Failed to read directory: {}", e))?;

    Ok(())
}

/// Cancel an active directory streaming session
#[command]
pub fn cancel_directory_stream(
    state: tauri::State<'_, DirectoryStreamState>,
    session_id: String,
) -> Result<(), String> {
    let guard = state
        .sessions
        .lock()
        .map_err(|e| format!("Failed to lock sessions: {}", e))?;

    if let Some(handle) = guard.get(&session_id) {
        handle.cancel_flag.store(true, Ordering::SeqCst);
    }

    Ok(())
}

#[command]
pub async fn get_file_metadata(path: LocationInput) -> Result<FileItem, String> {
    let (provider, location) = resolve_location(path)?;
    provider.get_file_metadata(&location).await
}

/// Validate a single path segment (folder name without slashes). The folder is made with the
/// name as given, so every rule reads it as given.
fn validate_path_segment(name: &str) -> Result<(), String> {
    // Refused on every computer.
    if name.trim().is_empty() {
        return Err("Folder name cannot be empty".to_string());
    }
    if name == "." || name == ".." {
        return Err("Folder name cannot be '.' or '..'".to_string());
    }
    // A control character does not show, so the folder would look like a sibling with another name.
    if name.chars().any(|ch| ch.is_control()) {
        return Err(format!("Folder name '{}' contains invalid characters", name));
    }

    // Windows refuses these characters and device names, and drops a final space or period.
    // Elsewhere they are part of the name.
    if cfg!(windows) {
        const INVALID_CHARS: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];
        if name.chars().any(|ch| INVALID_CHARS.contains(&ch)) {
            return Err(format!("Folder name '{}' contains invalid characters", name));
        }
        if name.ends_with([' ', '.']) {
            return Err(format!(
                "Folder name '{}' cannot end with a space or period",
                name
            ));
        }

        if is_reserved_device_name(name.split('.').next().unwrap_or(name)) {
            return Err(format!(
                "Folder name '{}' is reserved by the operating system",
                name
            ));
        }
    }

    Ok(())
}

#[command]
pub fn resolve_symlink_parent_command(path: String) -> Result<SymlinkResolution, String> {
    let expanded_path = expand_path(&path)?;
    let path = Path::new(&expanded_path);

    resolve_symlink_parent(path)
}

#[command]
pub fn create_folder(base_dir: String) -> Result<String, String> {
    if base_dir.trim().is_empty() {
        return Err("Base directory is required".to_string());
    }
    if base_dir.contains("://") {
        return Err("New folder creation is only supported for local paths".to_string());
    }

    let base_path = expand_path(&base_dir)?;
    if !base_path.exists() {
        return Err(format!("Base directory does not exist: {}", base_dir));
    }
    if !base_path.is_dir() {
        return Err("Base path is not a directory".to_string());
    }

    let base_canon =
        fs::canonicalize(&base_path).map_err(|e| format!("Failed to resolve base dir: {}", e))?;

    #[cfg(target_os = "macos")]
    let _scope_guard = macos_security::retain_access(&base_canon)?;

    let desired = "New Folder";

    for attempt in 0..1000usize {
        let candidate_name = if attempt == 0 {
            desired.to_string()
        } else {
            format!("{} ({})", desired, attempt)
        };
        let candidate_path = base_path.join(&candidate_name);
        match fs::create_dir(&candidate_path) {
            Ok(()) => {
                let created_canon = fs::canonicalize(&candidate_path)
                    .map_err(|e| format!("Failed to resolve created folder: {}", e))?;
                if !created_canon.starts_with(&base_canon) {
                    let _ = fs::remove_dir(&candidate_path);
                    return Err("Folder creation escaped the base directory".to_string());
                }

                #[cfg(target_os = "macos")]
                macos_security::persist_bookmark(&candidate_path, "creating directory");

                return Ok(candidate_path.to_string_lossy().to_string());
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("Failed to create folder: {}", err)),
        }
    }

    Err("Unable to create a unique folder name".to_string())
}

#[command]
pub fn create_file(base_dir: String) -> Result<String, String> {
    if base_dir.trim().is_empty() {
        return Err("Base directory is required".to_string());
    }
    if base_dir.contains("://") {
        return Err("New file creation is only supported for local paths".to_string());
    }

    let base_path = expand_path(&base_dir)?;
    if !base_path.exists() {
        return Err(format!("Base directory does not exist: {}", base_dir));
    }
    if !base_path.is_dir() {
        return Err("Base path is not a directory".to_string());
    }

    let base_canon =
        fs::canonicalize(&base_path).map_err(|e| format!("Failed to resolve base dir: {}", e))?;

    #[cfg(target_os = "macos")]
    let _scope_guard = macos_security::retain_access(&base_canon)?;

    let desired = "Untitled";

    for attempt in 0..1000usize {
        let candidate_name = if attempt == 0 {
            desired.to_string()
        } else {
            format!("{} ({})", desired, attempt)
        };
        let candidate_path = base_path.join(&candidate_name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate_path)
        {
            Ok(_file) => {
                let created_canon = fs::canonicalize(&candidate_path)
                    .map_err(|e| format!("Failed to resolve created file: {}", e))?;
                if !created_canon.starts_with(&base_canon) {
                    let _ = fs::remove_file(&candidate_path);
                    return Err("File creation escaped the base directory".to_string());
                }

                #[cfg(target_os = "macos")]
                macos_security::persist_bookmark(&candidate_path, "creating file");

                return Ok(candidate_path.to_string_lossy().to_string());
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(format!("Failed to create file: {}", err)),
        }
    }

    Err("Unable to create a unique file name".to_string())
}

/// Create nested folders from a slash-delimited path (VSCode-style).
/// For example, "foo/bar/baz" creates all three directories.
/// Returns the full path to the deepest created directory.
#[command]
pub fn create_nested_folders(base_dir: String, nested_path: String) -> Result<String, String> {
    if base_dir.trim().is_empty() {
        return Err("Base directory is required".to_string());
    }
    if base_dir.contains("://") {
        return Err("Nested folder creation is only supported for local paths".to_string());
    }

    let base_path = expand_path(&base_dir)?;
    if !base_path.exists() {
        return Err(format!("Base directory does not exist: {}", base_dir));
    }
    if !base_path.is_dir() {
        return Err("Base path is not a directory".to_string());
    }

    let base_canon =
        fs::canonicalize(&base_path).map_err(|e| format!("Failed to resolve base dir: {}", e))?;

    #[cfg(target_os = "macos")]
    let _scope_guard = macos_security::retain_access(&base_canon)?;

    let normalized = with_slashes(&nested_path);
    if normalized.trim().is_empty() {
        return Err("Nested path cannot be empty".to_string());
    }

    // Reject absolute paths
    if normalized.starts_with('/') || Path::new(&normalized).is_absolute() {
        return Err("Nested path cannot be absolute".to_string());
    }

    // Split into segments and validate each
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();

    if segments.is_empty() {
        return Err("Nested path cannot be empty".to_string());
    }

    for segment in &segments {
        validate_path_segment(segment)?;
    }

    // A link inside the base folder can lead outside it. Each part that already exists is
    // checked before anything is made, so nothing is created outside the base.
    let mut target_path = base_path.clone();
    for segment in &segments {
        target_path = target_path.join(segment);
        if let Ok(existing) = fs::canonicalize(&target_path) {
            if !existing.starts_with(&base_canon) {
                return Err("Folder creation escaped the base directory".to_string());
            }
        }
    }

    fs::create_dir_all(&target_path)
        .map_err(|e| format!("Failed to create nested folders: {}", e))?;

    #[cfg(target_os = "macos")]
    macos_security::persist_bookmark(&target_path, "creating nested directories");

    Ok(target_path.to_string_lossy().to_string())
}

#[command]
pub async fn create_directory_command(path: LocationInput) -> Result<(), String> {
    let (provider, location) = resolve_location(path)?;
    let capabilities = provider.capabilities(&location);
    if !capabilities.can_create_directories {
        return Err("Provider does not support creating directories".to_string());
    }
    provider.create_directory(&location).await
}

#[command]
pub async fn delete_file(path: LocationInput) -> Result<(), String> {
    let (provider, location) = resolve_location(path)?;
    let capabilities = provider.capabilities(&location);
    if !capabilities.can_delete {
        return Err("Provider does not support deleting items".to_string());
    }
    provider.delete(&location).await
}

/// Deletes a remote item that Marlin's cut stands for, once a paste has written its copy. The
/// stamp comes from the cut the paste read at its start. The copy holds the bytes downloaded at
/// the cut, so an item that changed since then stays: deleting it would lose the change.
#[command]
pub async fn delete_cut_original(
    path: String,
    stamp: crate::clipboard::Stamp,
) -> Result<(), String> {
    let item = get_file_metadata(LocationInput::Raw(path.clone())).await?;
    if stamp.racy {
        return Err(format!(
            "{} was saved too close to the cut for Marlin to tell whether it changed, so it stays.",
            item.name
        ));
    }
    if !stamp.matches(item.size, item.modified) {
        return Err(format!("{} changed after it was cut, so it stays.", item.name));
    }
    delete_file(LocationInput::Raw(path)).await
}

/// Whether the OS trash can take an item at `place`, on the filesystem `info` describes, without making a trash folder on a remote.
fn has_os_trash(place: &Path, info: &fs_utils::FsInfo) -> bool {
    // A FUSE filesystem on a disk of this computer, such as ntfs-3g's NTFS (`fuseblk`), keeps its trash folder on that disk, like any USB drive.
    if !info.is_network_or_fuse || info.fs_type == "fuseblk" {
        return true;
    }
    // A home folder on a network filesystem holds the desktop's trash, `$XDG_DATA_HOME/Trash`, and the OS trash moves an item from inside the home folder into it. The `trash` crate picks a trash by the mount point of the item's real folder, so a place reached through a link, or another mount of the same remote with the same device, would get a trash folder of its own: only a place whose real path is inside the home folder qualifies.
    #[cfg(target_os = "linux")]
    if dirs::home_dir()
        .and_then(|home| fs::canonicalize(home).ok())
        .zip(fs::canonicalize(place).ok())
        .is_some_and(|(home, place)| place.starts_with(home))
        && dirs::data_dir()
            .and_then(|data| fs::metadata(data).ok())
            .is_some_and(|data| fs_utils::device(&data) == info.volume)
    {
        return true;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = place;
    false
}

impl NoTrash {
    /// The answer for an item on the filesystem `info` describes, at `place`: `None` when the OS trash may take it.
    fn on(place: &Path, info: &fs_utils::FsInfo) -> Option<Self> {
        if has_os_trash(place, info) {
            return None;
        }
        // A place reached through a link is looked up by its real path too.
        let mounted = crate::mount_helper::find_mount(place.to_string_lossy().into_owned())
            .or_else(|| {
                let real = fs::canonicalize(place).ok()?;
                crate::mount_helper::find_mount(real.to_string_lossy().into_owned())
            });
        if mounted.is_some_and(|mounted| mounted.mount.provider == "gdrive") {
            Some(Self::GoogleDrive)
        } else {
            Some(Self::Remote)
        }
    }

    /// The answer for items in several folders, from each folder's own answer. A mix gets the answer that warns the most.
    fn of(folders: &[Option<Self>]) -> Option<Self> {
        if folders.iter().all(Option::is_none) {
            None
        } else if folders.iter().all(|folder| *folder == Some(Self::GoogleDrive)) {
            Some(Self::GoogleDrive)
        } else {
            Some(Self::Remote)
        }
    }
}

#[command]
pub async fn trash_paths(app: AppHandle, paths: Vec<String>) -> Result<TrashPathsResponse, String> {
    trash_items(&app.state::<TrashUndoState>(), paths).await
}

/// The body of `trash_paths`. It takes the undo state instead of the app, so a test can run it.
async fn trash_items(
    state: &TrashUndoState,
    paths: Vec<String>,
) -> Result<TrashPathsResponse, String> {
    if paths.is_empty() {
        return Ok(TrashPathsResponse {
            trashed: Vec::new(),
            undo_token: None,
            no_trash: None,
        });
    }

    let mut expanded: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for original in paths {
        let path_buf = expand_path(&original)?;
        if !path_buf.exists() {
            return Err(format!("Path does not exist: {}", original));
        }
        expanded.push(path_buf);
    }

    // The folder that holds an item decides, so a link on the disk to an item in a mount goes to the Trash like any link. Items of one folder share its answer.
    let mut folders: BTreeMap<&Path, fs_utils::FsInfo> = BTreeMap::new();
    for path in &expanded {
        let folder = path.parent().unwrap_or(path);
        let info = match folders.entry(folder) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(slot) => slot.insert(fs_utils::get_fs_info(folder)?),
        };
        // A remote volume mounted in the folder is not one of its items. The OS trash would make its trash folder on that volume, then fail to move it.
        let metadata = fs::symlink_metadata(path)
            .map_err(|err| format!("Failed to get metadata: {err}"))?;
        if metadata.is_dir()
            && fs_utils::device(&metadata) != info.volume
            && !has_os_trash(path, &fs_utils::get_fs_info(path)?)
        {
            return Err(format!(
                "{}: it is another drive or volume, so it was left in place",
                path.display()
            ));
        }
    }
    let answers: Vec<Option<NoTrash>> = folders
        .iter()
        .map(|(folder, info)| NoTrash::on(folder, info))
        .collect();
    if let Some(no_trash) = NoTrash::of(&answers) {
        return Ok(TrashPathsResponse {
            trashed: Vec::new(),
            undo_token: None,
            no_trash: Some(no_trash),
        });
    }

    let original_paths: Vec<String> = expanded
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();

    let delete_targets: Vec<PathBuf> = expanded.clone();

    // Capture trash state BEFORE deletion on Windows/Linux for undo tracking
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    let before_ids: HashSet<OsString> = {
        let before = os_limited::list().map_err(|err| format!("Failed to inspect trash: {err}"))?;
        before.into_iter().map(|item| item.id).collect()
    };

    #[cfg(target_os = "macos")]
    let mac_records = {
        let task_paths = delete_targets.clone();
        let task_result =
            tauri::async_runtime::spawn_blocking(move || macos_trash_items(&task_paths))
                .await
                .map_err(|err| format!("Failed to join trash task: {err}"))?;

        match task_result {
            Ok(records) => records,
            Err(err) => {
                let lowered = err.to_lowercase();
                if lowered.contains("operation not permitted") || lowered.contains("permission") {
                    return Ok(TrashPathsResponse {
                        trashed: Vec::new(),
                        undo_token: None,
                        no_trash: Some(NoTrash::Refused),
                    });
                }
                return Err(err);
            }
        }
    };

    #[cfg(not(target_os = "macos"))]
    {
        let delete_result =
            tauri::async_runtime::spawn_blocking(move || trash::delete_all(delete_targets.iter()))
                .await
                .map_err(|err| format!("Failed to join trash task: {err}"))?;

        if let Err(err) = delete_result {
            return Err(err.to_string());
        }
    }

    cleanup_trash_undo_records(state);

    let undo_token: Option<String> = {
        #[cfg(target_os = "macos")]
        {
            if mac_records.is_empty() {
                None
            } else {
                let token = Uuid::new_v4().to_string();
                let record = TrashUndoRecord {
                    kind: crate::state::TrashUndoKind::MacItems(mac_records.clone()),
                    original_paths: original_paths.clone(),
                    created_at: Instant::now(),
                };
                if let Ok(mut records) = state.records.lock() {
                    records.insert(token.clone(), record);
                }
                Some(token)
            }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            let normalized_targets: HashSet<String> = expanded
                .iter()
                .map(|path| normalize_path_for_compare(path))
                .collect();
            let after = os_limited::list()
                .map_err(|err| format!("Failed to inspect trash after deletion: {err}"))?;

            let mut new_items = Vec::new();
            for item in after {
                if before_ids.contains(&item.id) {
                    continue;
                }

                if normalized_targets.contains(&normalize_path_for_compare(&item.original_path())) {
                    new_items.push(item);
                }
            }

            if !new_items.is_empty() {
                let token = Uuid::new_v4().to_string();
                let record = TrashUndoRecord {
                    kind: crate::state::TrashUndoKind::Items(new_items),
                    original_paths: original_paths.clone(),
                    created_at: Instant::now(),
                };
                if let Ok(mut records) = state.records.lock() {
                    records.insert(token.clone(), record);
                }
                Some(token)
            } else {
                None
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            None
        }
    };

    Ok(TrashPathsResponse {
        trashed: original_paths,
        undo_token,
        no_trash: None,
    })
}

#[command]
pub async fn undo_trash(app: AppHandle, token: String) -> Result<UndoTrashResponse, String> {
    if token.trim().is_empty() {
        return Err("Undo token is required".to_string());
    }

    let state = app.state::<TrashUndoState>();
    cleanup_trash_undo_records(&state);

    let record = {
        let mut records = state
            .records
            .lock()
            .map_err(|_| "Failed to access undo state".to_string())?;
        records.remove(&token)
    };

    let Some(record) = record else {
        return Err("Undo request is no longer available.".to_string());
    };

    #[cfg(target_os = "macos")]
    {
        match record.kind {
            crate::state::TrashUndoKind::MacItems(items) => {
                let restore_items = items.clone();
                let restore_result = tauri::async_runtime::spawn_blocking(move || {
                    macos_restore_items(&restore_items)
                })
                .await
                .map_err(|err| format!("Failed to join restore task: {err}"))?;

                if let Err(err) = restore_result {
                    return Err(err);
                }
            }
        }

        return Ok(UndoTrashResponse {
            restored: record.original_paths,
        });
    }

    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        match record.kind {
            crate::state::TrashUndoKind::Items(items) => {
                let restore_result =
                    tauri::async_runtime::spawn_blocking(move || os_limited::restore_all(items))
                        .await
                        .map_err(|err| format!("Failed to join restore task: {err}"))?;
                if let Err(err) = restore_result {
                    return Err(err.to_string());
                }
            }
            #[allow(unreachable_patterns)]
            _ => {
                return Err("Undo is not supported on this platform.".to_string());
            }
        }

        return Ok(UndoTrashResponse {
            restored: record.original_paths,
        });
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = record;
        return Err("Undo is not supported on this platform.".to_string());
    }
}

#[command]
pub async fn delete_paths_permanently(
    app: AppHandle,
    paths: Vec<String>,
    request_id: String,
) -> Result<DeletePathsResponse, String> {
    if paths.is_empty() {
        return Ok(DeletePathsResponse {
            deleted: Vec::new(),
        });
    }

    let mut expanded: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for original in paths {
        let path_buf = expand_path(&original)?;
        if fs::symlink_metadata(&path_buf).is_err() {
            return Err(format!("Path does not exist: {}", original));
        }
        expanded.push(path_buf);
    }

    let total = expanded.len();
    let original_paths: Vec<String> = expanded
        .iter()
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    let targets: Vec<PathBuf> = expanded.clone();

    let app_handle = app.clone();
    let request_id_clone = request_id.clone();

    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        for (idx, target) in targets.iter().enumerate() {
            let current_path = target.to_string_lossy().to_string();
            emit_delete_progress_update(
                &app_handle,
                DeleteProgressUpdatePayload {
                    request_id: request_id_clone.clone(),
                    current_path: Some(current_path.clone()),
                    completed: idx,
                    total,
                    finished: false,
                    error: None,
                },
            );

            if let Err(err) = delete_file_or_directory(target) {
                emit_delete_progress_update(
                    &app_handle,
                    DeleteProgressUpdatePayload {
                        request_id: request_id_clone.clone(),
                        current_path: Some(current_path),
                        completed: idx,
                        total,
                        finished: true,
                        error: Some(err.clone()),
                    },
                );
                return Err(err);
            }
        }

        emit_delete_progress_update(
            &app_handle,
            DeleteProgressUpdatePayload {
                request_id: request_id_clone,
                current_path: None,
                completed: total,
                total,
                finished: true,
                error: None,
            },
        );

        Ok(())
    })
    .await
    .map_err(|err| format!("Failed to join delete task: {err}"))??;

    Ok(DeletePathsResponse {
        deleted: original_paths,
    })
}

#[command]
pub async fn rename_file(from_path: LocationInput, to_path: LocationInput) -> Result<(), String> {
    let (from_provider, from_location) = resolve_location(from_path)?;
    let (_, to_location) = resolve_location(to_path)?;

    if from_location.scheme() != to_location.scheme() {
        return Err("Renaming across different providers is not supported".to_string());
    }

    let capabilities = from_provider.capabilities(&from_location);
    if !capabilities.can_rename {
        return Err("Provider does not support renaming".to_string());
    }

    // When both locations share the same scheme we can rely on the source provider.
    from_provider.rename(&from_location, &to_location).await
}

#[command]
pub async fn move_file(from_path: LocationInput, to_path: LocationInput) -> Result<(), String> {
    let (from_provider, from_location) = resolve_location(from_path)?;
    let (_, to_location) = resolve_location(to_path)?;

    if from_location.scheme() != to_location.scheme() {
        return Err("Moving across different providers is not yet supported".to_string());
    }

    let capabilities = from_provider.capabilities(&from_location);
    if !capabilities.can_move {
        return Err("Provider does not support move operations".to_string());
    }

    from_provider.move_item(&from_location, &to_location).await
}

fn filename_from_location(loc: &Location) -> Option<String> {
    if loc.scheme() == "file" {
        let path = loc.to_path_string();
        Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
    } else {
        let p = loc.path().trim_end_matches('/');
        p.rsplit('/')
            .next()
            .and_then(|s| (!s.is_empty()).then_some(s.to_string()))
    }
}

fn join_dest_raw(dest_scheme: &str, dest_dir_raw: &str, name: &str) -> String {
    if dest_scheme == "file" {
        PathBuf::from(dest_dir_raw)
            .join(name)
            .to_string_lossy()
            .to_string()
    } else if dest_dir_raw.ends_with('/') {
        format!("{dest_dir_raw}{name}")
    } else {
        format!("{dest_dir_raw}/{name}")
    }
}

fn emit_clipboard_progress_init(
    app: &AppHandle,
    operation: String,
    destination: String,
    total: usize,
) {
    emit_clipboard_progress_update(
        app,
        ClipboardProgressUpdatePayload {
            operation: Some(operation),
            destination: Some(destination),
            current_item: None,
            completed: 0,
            total,
            finished: false,
            error: None,
        },
    );
}

fn emit_clipboard_progress_item(
    app: &AppHandle,
    current_item: Option<String>,
    completed: usize,
    total: usize,
    error: Option<String>,
) {
    emit_clipboard_progress_update(
        app,
        ClipboardProgressUpdatePayload {
            operation: None,
            destination: None,
            current_item,
            completed,
            total,
            finished: false,
            error,
        },
    );
}

fn emit_clipboard_progress_finish(
    app: &AppHandle,
    operation: String,
    destination: String,
    completed: usize,
    total: usize,
    error: Option<String>,
) {
    emit_clipboard_progress_update(
        app,
        ClipboardProgressUpdatePayload {
            operation: Some(operation),
            destination: Some(destination),
            current_item: None,
            completed,
            total,
            finished: true,
            error,
        },
    );
}

#[command]
pub async fn paste_items_to_location(
    app: AppHandle,
    destination: LocationInput,
    source_paths: Vec<LocationInput>,
    is_cut: bool,
) -> Result<crate::clipboard::PasteResult, String> {
    use crate::clipboard::PasteResult;
    use crate::locations::LocationInput as LI;

    let total_items = source_paths.len();
    if total_items == 0 {
        return Ok(PasteResult {
            pasted_paths: vec![],
            kept_paths: vec![],
            links_kept: 0,
            skipped_count: 0,
            error_message: Some("No source paths provided".to_string()),
            cancelled: false,
        });
    }

    let (_, dest_location) = resolve_location(destination)?;
    let dest_scheme = dest_location.scheme().to_string();
    let dest_dir_raw = if dest_scheme == "file" {
        dest_location.to_path_string()
    } else {
        dest_location.raw().to_string()
    };

    let dest_dir_path: Option<PathBuf> = if dest_scheme == "file" {
        let p = PathBuf::from(&dest_dir_raw);
        if !p.exists() {
            return Err(format!(
                "Destination does not exist: {}",
                p.to_string_lossy()
            ));
        }
        if !p.is_dir() {
            return Err(format!(
                "Destination is not a directory: {}",
                p.to_string_lossy()
            ));
        }
        Some(p)
    } else {
        None
    };

    let operation_label = if is_cut {
        "Moving items".to_string()
    } else {
        "Copying items".to_string()
    };
    emit_clipboard_progress_init(
        &app,
        operation_label.clone(),
        dest_dir_raw.clone(),
        total_items,
    );

    let mut pasted_paths: Vec<String> = Vec::new();
    let mut kept_paths: Vec<String> = Vec::new();
    let mut links_kept = 0usize;
    let mut skipped_count = 0usize;
    let mut completed = 0usize;
    let mut last_error: Option<String> = None;
    let mut apply_to_all_action: Option<ConflictAction> = None;
    let mut conflict_index = 0usize;
    let mut cancelled = false;
    let operation_str = if is_cut { "move" } else { "copy" };

    for input in source_paths {
        if cancelled {
            skipped_count += 1;
            completed += 1;
            emit_clipboard_progress_item(&app, None, completed, total_items, None);
            continue;
        }
        let (source_provider, source_location) = match resolve_location(input) {
            Ok(v) => v,
            Err(e) => {
                skipped_count += 1;
                completed += 1;
                last_error = Some(e);
                emit_clipboard_progress_item(
                    &app,
                    None,
                    completed,
                    total_items,
                    last_error.clone(),
                );
                continue;
            }
        };

        let source_scheme = source_location.scheme().to_string();
        // A listed name is used whole. A source whose name is not one name on this computer is
        // skipped: on Windows `..\proof.pdf` would land outside the folder.
        let name = match filename_from_location(&source_location) {
            Some(n) if is_one_name(&n) => n,
            other => {
                skipped_count += 1;
                completed += 1;
                last_error = Some(match other {
                    Some(n) => format!("'{n}' cannot be a file name on this computer"),
                    None => "Unable to determine file name".to_string(),
                });
                emit_clipboard_progress_item(
                    &app,
                    None,
                    completed,
                    total_items,
                    last_error.clone(),
                );
                continue;
            }
        };

        emit_clipboard_progress_item(&app, Some(name.clone()), completed, total_items, None);

        log::debug!(
            "paste_items_to_location: source_scheme={}, dest_scheme={}, name={}",
            source_scheme,
            dest_scheme,
            name
        );
        let result: Result<Option<String>, String> =
            match (source_scheme.as_str(), dest_scheme.as_str()) {
                ("file", "file") => {
                    let Some(dest_dir) = dest_dir_path.as_ref() else {
                        return Err("Local destination directory is required".to_string());
                    };
                    let candidate = dest_dir.join(&name);
                    let source_path = PathBuf::from(source_location.to_path_string());
                    let kind = if is_cut {
                        fs_utils::Transfer::Move
                    } else {
                        fs_utils::Transfer::Copy
                    };

                    let placement = if source_path
                        .canonicalize()
                        .ok()
                        .and_then(|path| path.parent().map(Path::to_path_buf))
                        .and_then(|parent| parent.canonicalize().ok())
                        .as_ref()
                        == dest_dir.canonicalize().ok().as_ref()
                    {
                        completed += 1;
                        emit_clipboard_progress_item(&app, None, completed, total_items, None);
                        continue;
                    } else if candidate
                        .canonicalize()
                        .ok()
                        .zip(source_path.canonicalize().ok())
                        .is_some_and(|(candidate, source)| candidate == source)
                    {
                        Ok(Placement::Skip)
                    } else {
                        match path_taken(&candidate) {
                            Err(err) => Err(err),
                            Ok(false) => Ok(Placement::TransferTo(candidate)),
                            Ok(true) => {
                                // Conflict detected — resolve it
                                let (action, custom_name) = if let Some(ref stored) = apply_to_all_action {
                                    (stored.clone(), None)
                                } else {
                                    conflict_index += 1;
                                    let remaining = total_items.saturating_sub(completed + 1);
                                    let source_info = build_local_conflict_info(&source_path)?;
                                    let dest_info = build_local_conflict_info(&candidate)?;
                                    match ask_user_about_conflict(
                                        &app,
                                        source_info,
                                        dest_info,
                                        conflict_index,
                                        remaining,
                                        operation_str,
                                    )
                                    .await
                                    {
                                        Ok(resolution) => {
                                            let a = resolution.action.clone();
                                            let cn = resolution.custom_name.clone();
                                            if resolution.apply_to_all {
                                                apply_to_all_action = Some(resolution.action);
                                            }
                                            (a, cn)
                                        }
                                        Err(e) if e == "CONFLICT_CANCELLED" => {
                                            cancelled = true;
                                            skipped_count += 1;
                                            completed += 1;
                                            emit_clipboard_progress_item(
                                                &app,
                                                None,
                                                completed,
                                                total_items,
                                                None,
                                            );
                                            continue;
                                        }
                                        Err(e) => return Err(e),
                                    }
                                };

                                local_conflict_placement(
                                    &action,
                                    custom_name.as_deref(),
                                    &source_path,
                                    dest_dir,
                                    &name,
                                    kind,
                                )
                            }
                        }
                    };
                    match placement {
                        Ok(placement) => tokio::task::spawn_blocking(move || {
                            place_local_item(&source_path, placement, kind)
                        })
                        .await
                        .unwrap_or_else(|err| Err(format!("Task join error: {err}")))
                        .map(|placed| {
                            placed.map(|placed| {
                                let path = placed.path.to_string_lossy().into_owned();
                                if placed.links_kept > 0 {
                                    links_kept += placed.links_kept;
                                    kept_paths.push(path.clone());
                                }
                                path
                            })
                        }),
                        Err(err) => Err(err),
                    }
                }
                (src, dst) if src == dst => {
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &name);
                    let (dest_provider, dest_item_location) =
                        resolve_location(LI::Raw(dest_raw.clone()))?;

                    // Check if destination already exists via provider metadata — reuse result for conflict info
                    let dest_meta_result =
                        dest_provider.get_file_metadata(&dest_item_location).await;
                    let dest_exists = dest_meta_result.is_ok();

                    if dest_exists {
                        let (action, custom_name) = if let Some(ref stored) = apply_to_all_action {
                            (stored.clone(), None)
                        } else {
                            conflict_index += 1;
                            let remaining = total_items.saturating_sub(completed + 1);
                            // Build source info from provider metadata
                            let source_meta =
                                source_provider.get_file_metadata(&source_location).await;
                            let source_info = match source_meta {
                                Ok(meta) => ConflictFileInfo {
                                    name: meta.name.clone(),
                                    path: source_location.raw().to_string(),
                                    size: meta.size,
                                    modified: meta.modified.to_rfc3339(),
                                    is_directory: meta.is_directory,
                                    extension: meta.extension.clone(),
                                },
                                Err(_) => ConflictFileInfo {
                                    name: name.clone(),
                                    path: source_location.raw().to_string(),
                                    size: 0,
                                    modified: String::new(),
                                    is_directory: false,
                                    extension: Path::new(&name)
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .map(|s| s.to_string()),
                                },
                            };
                            // Reuse the metadata we already fetched for existence check
                            let dest_info = match dest_meta_result {
                                Ok(ref meta) => ConflictFileInfo {
                                    name: meta.name.clone(),
                                    path: dest_raw.clone(),
                                    size: meta.size,
                                    modified: meta.modified.to_rfc3339(),
                                    is_directory: meta.is_directory,
                                    extension: meta.extension.clone(),
                                },
                                Err(_) => ConflictFileInfo {
                                    name: name.clone(),
                                    path: dest_raw.clone(),
                                    size: 0,
                                    modified: String::new(),
                                    is_directory: false,
                                    extension: Path::new(&name)
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .map(|s| s.to_string()),
                                },
                            };
                            match ask_user_about_conflict(
                                &app,
                                source_info,
                                dest_info,
                                conflict_index,
                                remaining,
                                operation_str,
                            )
                            .await
                            {
                                Ok(res) => {
                                    let a = res.action.clone();
                                    let cn = res.custom_name.clone();
                                    if res.apply_to_all {
                                        apply_to_all_action = Some(res.action);
                                    }
                                    (a, cn)
                                }
                                Err(e) if e == "CONFLICT_CANCELLED" => {
                                    cancelled = true;
                                    skipped_count += 1;
                                    completed += 1;
                                    emit_clipboard_progress_item(
                                        &app,
                                        None,
                                        completed,
                                        total_items,
                                        None,
                                    );
                                    continue;
                                }
                                Err(e) => return Err(e),
                            }
                        };
                        match action {
                            ConflictAction::Skip => Ok(None),
                            ConflictAction::Replace => {
                                // Guard: don't delete+copy if source and dest are the same location
                                if source_location.raw() == dest_item_location.raw() {
                                    Ok(Some(dest_raw))
                                } else {
                                    let _ = dest_provider.delete(&dest_item_location).await;
                                    let op = if is_cut {
                                        source_provider
                                            .move_item(&source_location, &dest_item_location)
                                            .await
                                    } else {
                                        source_provider
                                            .copy(&source_location, &dest_item_location)
                                            .await
                                    };
                                    op.map(|()| Some(dest_raw))
                                }
                            }
                            // Merge not supported for remote providers — fall back to KeepBoth
                            ConflictAction::Merge | ConflictAction::KeepBoth => {
                                let stem = Path::new(&name)
                                    .file_stem()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(&name);
                                let ext = Path::new(&name).extension().and_then(|e| e.to_str());
                                let mut resolved: Option<String> = None;
                                for i in 2..1000usize {
                                    let candidate_name = if let Some(e) = ext {
                                        format!("{stem} ({i}).{e}")
                                    } else {
                                        format!("{stem} ({i})")
                                    };
                                    let candidate_raw =
                                        join_dest_raw(&dest_scheme, &dest_dir_raw, &candidate_name);
                                    let (_, candidate_loc) =
                                        resolve_location(LI::Raw(candidate_raw.clone()))?;
                                    if dest_provider
                                        .get_file_metadata(&candidate_loc)
                                        .await
                                        .is_err()
                                    {
                                        let op = if is_cut {
                                            source_provider
                                                .move_item(&source_location, &candidate_loc)
                                                .await
                                        } else {
                                            source_provider
                                                .copy(&source_location, &candidate_loc)
                                                .await
                                        };
                                        op?;
                                        resolved = Some(candidate_raw);
                                        break;
                                    }
                                }
                                match resolved {
                                Some(path) => Ok(Some(path)),
                                None => Err(
                                    "Unable to allocate unique destination name after 999 attempts"
                                        .to_string(),
                                ),
                            }
                            }
                            ConflictAction::Rename => {
                                let raw_name =
                                    custom_name.ok_or("Rename requires a custom name")?;
                                let safe_name = checked_conflict_name(&raw_name)?;
                                let renamed_raw =
                                    join_dest_raw(&dest_scheme, &dest_dir_raw, &safe_name);
                                let (rp, renamed_location) =
                                    resolve_location(LI::Raw(renamed_raw.clone()))?;
                                // Check if the renamed target already exists
                                if rp.get_file_metadata(&renamed_location).await.is_ok() {
                                    return Err(format!(
                                        "A file named '{safe_name}' already exists"
                                    ));
                                }
                                let op = if is_cut {
                                    source_provider
                                        .move_item(&source_location, &renamed_location)
                                        .await
                                } else {
                                    source_provider
                                        .copy(&source_location, &renamed_location)
                                        .await
                                };
                                op.map(|()| Some(renamed_raw))
                            }
                        }
                    } else {
                        let op = if is_cut {
                            source_provider
                                .move_item(&source_location, &dest_item_location)
                                .await
                        } else {
                            source_provider
                                .copy(&source_location, &dest_item_location)
                                .await
                        };
                        op.map(|()| Some(dest_raw))
                    }
                }
                // These uploads take one file. A folder waits for its provider to move onto
                // its mount (decision 0009, choice 11).
                ("file", "gdrive" | "smb" | "sftp")
                    if !Path::new(&source_location.to_path_string()).is_file() =>
                {
                    Err(if Path::new(&source_location.to_path_string()).is_dir() {
                        "A folder cannot be copied or moved to a remote location yet. Copy or move the files inside it instead.".to_string()
                    } else {
                        format!("{name} is missing or is not a file")
                    })
                }
                ("file", "gdrive") => {
                    let email = crate::locations::gdrive::account(&dest_location)?;
                    let folder_id = get_folder_id_by_path(email, dest_location.path()).await?;
                    let local_path = PathBuf::from(source_location.to_path_string());
                    upload_file_to_gdrive(email, &local_path, &folder_id, &name).await?;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &name);
                    if is_cut {
                        match remove_uploaded_source(&local_path) {
                            Ok(true) => {
                                links_kept += 1;
                                kept_paths.push(dest_raw.clone());
                            }
                            Err(e) => last_error = Some(e),
                            Ok(false) => {}
                        }
                    }
                    Ok(Some(dest_raw))
                }
                ("gdrive", "file") => {
                    let Some(dest_dir) = dest_dir_path.as_ref() else {
                        return Err("Local destination directory is required".to_string());
                    };
                    let email = crate::locations::gdrive::account(&source_location)?;
                    let file_id = get_file_id_by_path(email, source_location.path()).await?;
                    let temp_path = download_file_to_temp(email, &file_id, &name).await?;

                    let candidate = dest_dir.join(&name);
                    let op_result = match path_taken(&candidate) {
                        Err(err) => Err(err),
                        Ok(false) => crate::fs_utils::transfer(
                            Path::new(&temp_path),
                            &candidate,
                            crate::fs_utils::Transfer::Copy,
                        )
                        .map(|_| Some(candidate.to_string_lossy().to_string())),
                        Ok(true) => {
                            // Conflict
                            let (action, custom_name) = if let Some(ref stored) = apply_to_all_action {
                                (stored.clone(), None)
                            } else {
                                conflict_index += 1;
                                let remaining = total_items.saturating_sub(completed + 1);
                                let mut source_info = build_local_conflict_info(Path::new(&temp_path))?;
                                // Override temp filename/path with real Google Drive name
                                source_info.name = name.clone();
                                source_info.path = source_location.raw().to_string();
                                let dest_info = build_local_conflict_info(&candidate)?;
                                match ask_user_about_conflict(
                                    &app,
                                    source_info,
                                    dest_info,
                                    conflict_index,
                                    remaining,
                                    operation_str,
                                )
                                .await
                                {
                                    Ok(res) => {
                                        let a = res.action.clone();
                                        let cn = res.custom_name.clone();
                                        if res.apply_to_all {
                                            apply_to_all_action = Some(res.action);
                                        }
                                        (a, cn)
                                    }
                                    Err(e) if e == "CONFLICT_CANCELLED" => {
                                        let _ = fs::remove_file(&temp_path);
                                        cancelled = true;
                                        skipped_count += 1;
                                        completed += 1;
                                        emit_clipboard_progress_item(
                                            &app,
                                            None,
                                            completed,
                                            total_items,
                                            None,
                                        );
                                        continue;
                                    }
                                    Err(e) => {
                                        let _ = fs::remove_file(&temp_path);
                                        return Err(e);
                                    }
                                }
                            };
                            match action {
                                ConflictAction::Skip => {
                                    let _ = fs::remove_file(&temp_path);
                                    skipped_count += 1;
                                    completed += 1;
                                    emit_clipboard_progress_item(
                                        &app,
                                        None,
                                        completed,
                                        total_items,
                                        None,
                                    );
                                    continue;
                                }
                                ConflictAction::Replace => delete_file_or_directory(&candidate)
                                    .and_then(|_| {
                                        crate::fs_utils::transfer(
                                            Path::new(&temp_path),
                                            &candidate,
                                            crate::fs_utils::Transfer::Copy,
                                        )
                                    })
                                    .map(|_| Some(candidate.to_string_lossy().to_string())),
                                // Merge not supported for cross-provider — use KeepBoth
                                ConflictAction::KeepBoth | ConflictAction::Merge => {
                                    allocate_unique_path(dest_dir.as_path(), &name, None).and_then(
                                        |dest_path| {
                                            crate::fs_utils::transfer(
                                                Path::new(&temp_path),
                                                &dest_path,
                                                crate::fs_utils::Transfer::Copy,
                                            )
                                            .map(|_| Some(dest_path.to_string_lossy().to_string()))
                                        },
                                    )
                                }
                                ConflictAction::Rename => custom_name
                                    .as_deref()
                                    .ok_or_else(|| "Rename requires a custom name".to_string())
                                    .and_then(|raw_name| checked_conflict_name(raw_name))
                                    .and_then(|safe_name| {
                                        let dest_path = dest_dir.join(&safe_name);
                                        if path_taken(&dest_path)? {
                                            Err(format!("A file named '{safe_name}' already exists"))
                                        } else {
                                            crate::fs_utils::transfer(
                                                Path::new(&temp_path),
                                                &dest_path,
                                                crate::fs_utils::Transfer::Copy,
                                            )
                                            .map(|_| Some(dest_path.to_string_lossy().to_string()))
                                        }
                                    }),
                            }
                        }
                    };

                    // Ensure temp file is removed after copy/move logic
                    let _ = fs::remove_file(&temp_path);

                    match op_result {
                        Ok(Some(out)) => {
                            if is_cut {
                                if let Err(e) = source_provider.delete(&source_location).await {
                                    last_error =
                                        Some(format!("Moved but failed to delete source: {e}"));
                                }
                            }
                            Ok(Some(out))
                        }
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    }
                }
                #[cfg(not(target_os = "windows"))]
                ("smb", "file") => {
                    let Some(dest_dir) = dest_dir_path.as_ref() else {
                        return Err("Local destination directory is required".to_string());
                    };

                    let from_authority = source_location
                        .authority()
                        .ok_or_else(|| "SMB source missing server".to_string())?;
                    let (hostname, share, from_rel) = crate::locations::smb::parse_smb_path(
                        from_authority,
                        source_location.path(),
                    )?;

                    let candidate = dest_dir.join(&name);
                    let resolved_dest: Result<PathBuf, String> = if path_taken(&candidate)? {
                        let (action, custom_name) = if let Some(ref stored) = apply_to_all_action {
                            (stored.clone(), None)
                        } else {
                            conflict_index += 1;
                            let remaining = total_items.saturating_sub(completed + 1);
                            // We don't have local source info for SMB, so build dest info only
                            let dest_info = build_local_conflict_info(&candidate)?;
                            let source_info = ConflictFileInfo {
                                name: name.clone(),
                                path: source_location.raw().to_string(),
                                size: 0, // SMB file size not easily available here
                                modified: String::new(),
                                is_directory: false,
                                extension: Path::new(&name)
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|s| s.to_string()),
                            };
                            match ask_user_about_conflict(
                                &app,
                                source_info,
                                dest_info,
                                conflict_index,
                                remaining,
                                operation_str,
                            )
                            .await
                            {
                                Ok(res) => {
                                    let a = res.action.clone();
                                    let cn = res.custom_name.clone();
                                    if res.apply_to_all {
                                        apply_to_all_action = Some(res.action);
                                    }
                                    (a, cn)
                                }
                                Err(e) if e == "CONFLICT_CANCELLED" => {
                                    cancelled = true;
                                    skipped_count += 1;
                                    completed += 1;
                                    emit_clipboard_progress_item(
                                        &app,
                                        None,
                                        completed,
                                        total_items,
                                        None,
                                    );
                                    continue;
                                }
                                Err(e) => return Err(e),
                            }
                        };
                        match action {
                            ConflictAction::Skip => {
                                skipped_count += 1;
                                completed += 1;
                                emit_clipboard_progress_item(
                                    &app,
                                    None,
                                    completed,
                                    total_items,
                                    None,
                                );
                                continue;
                            }
                            ConflictAction::Replace => {
                                delete_file_or_directory(&candidate)?;
                                Ok(candidate)
                            }
                            // Merge not supported for cross-provider — use KeepBoth
                            ConflictAction::KeepBoth | ConflictAction::Merge => {
                                Ok(allocate_unique_path(dest_dir.as_path(), &name, None)?)
                            }
                            ConflictAction::Rename => {
                                let raw_name = custom_name
                                    .as_deref()
                                    .ok_or("Rename requires a custom name")?;
                                let safe_name = checked_conflict_name(raw_name)?;
                                let dest_path = dest_dir.join(&safe_name);
                                if path_taken(&dest_path)? {
                                    Err(format!("A file named '{safe_name}' already exists"))
                                } else {
                                    Ok(dest_path)
                                }
                            }
                        }
                    } else {
                        Ok(candidate)
                    };
                    let dest_path = resolved_dest?;
                    let dest_path_string = dest_path.to_string_lossy().to_string();
                    let dest_path_clone = dest_path.clone();
                    let hostname_clone = hostname.clone();
                    let share_clone = share.clone();
                    let from_rel_clone = from_rel.clone();

                    tokio::task::spawn_blocking(move || -> Result<(), String> {
                        crate::locations::smb::download_file_from_smb(
                            &hostname_clone,
                            &share_clone,
                            &from_rel_clone,
                            &dest_path_clone,
                        )
                    })
                    .await
                    .map_err(|e| format!("Task failed: {e}"))??;

                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_path_string))
                }
                #[cfg(not(target_os = "windows"))]
                ("file", "smb") => {
                    let dest_authority = dest_location
                        .authority()
                        .ok_or_else(|| "SMB destination missing server".to_string())?;
                    let (hostname, share, dir_path) = crate::locations::smb::parse_smb_path(
                        dest_authority,
                        dest_location.path(),
                    )?;

                    let local_path = PathBuf::from(source_location.to_path_string());
                    let name_clone = name.clone();
                    let local_path_for_task = local_path.clone();

                    let uploaded_name =
                        tokio::task::spawn_blocking(move || -> Result<String, String> {
                            crate::locations::smb::upload_file_to_smb(
                                &local_path_for_task,
                                &hostname,
                                &share,
                                &dir_path,
                                &name_clone,
                            )
                        })
                        .await
                        .map_err(|e| format!("Task failed: {e}"))??;

                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        match remove_uploaded_source(&local_path) {
                            Ok(true) => {
                                links_kept += 1;
                                kept_paths.push(dest_raw.clone());
                            }
                            Err(e) => last_error = Some(e),
                            Ok(false) => {}
                        }
                    }
                    Ok(Some(dest_raw))
                }
                #[cfg(target_os = "windows")]
                ("file", "smb") => Err("SMB support is not available on Windows".to_string()),
                #[cfg(not(target_os = "windows"))]
                ("gdrive", "smb") => {
                    // Download from Google Drive to temp, then upload to SMB
                    log::debug!("gdrive→smb: starting for name={}", name);
                    let email = crate::locations::gdrive::account(&source_location)?;
                    let file_id = get_file_id_by_path(email, source_location.path()).await?;
                    let temp_path = download_file_to_temp(email, &file_id, &name).await?;
                    log::debug!("gdrive→smb: downloaded to temp_path={}", temp_path);
                    let local_path = PathBuf::from(&temp_path);

                    let dest_authority = dest_location
                        .authority()
                        .ok_or_else(|| "SMB destination missing server".to_string())?;
                    let (hostname, share, dir_path) = crate::locations::smb::parse_smb_path(
                        dest_authority,
                        dest_location.path(),
                    )?;

                    let name_clone = name.clone();
                    let local_path_clone = local_path.clone();
                    let uploaded_name =
                        tokio::task::spawn_blocking(move || -> Result<String, String> {
                            crate::locations::smb::upload_file_to_smb(
                                &local_path_clone,
                                &hostname,
                                &share,
                                &dir_path,
                                &name_clone,
                            )
                        })
                        .await
                        .map_err(|e| format!("Task failed: {e}"));

                    // Clean up temp file regardless of upload outcome
                    let _ = fs::remove_file(&local_path);

                    let uploaded_name = uploaded_name??;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_raw))
                }
                #[cfg(target_os = "windows")]
                ("gdrive", "smb") => Err("SMB support is not available on Windows".to_string()),
                // SFTP cross-provider paste
                ("sftp", "file") => {
                    let Some(dest_dir) = dest_dir_path.as_ref() else {
                        return Err("Local destination directory is required".to_string());
                    };

                    let (_, sftp_host, sftp_port, sftp_remote_path) =
                        crate::locations::sftp::parse_sftp_url(source_location.raw())?;

                    let dest_path = allocate_unique_path(dest_dir.as_path(), &name, None)?;
                    let dest_path_string = dest_path.to_string_lossy().to_string();

                    crate::locations::sftp::download_file_from_sftp(
                        &sftp_host,
                        sftp_port,
                        &sftp_remote_path,
                        &dest_path,
                    )
                    .await?;

                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_path_string))
                }
                ("file", "sftp") => {
                    let (_, sftp_host, sftp_port, sftp_dir_path) =
                        crate::locations::sftp::parse_sftp_url(dest_location.raw())?;

                    let local_path = PathBuf::from(source_location.to_path_string());
                    let uploaded_name = crate::locations::sftp::upload_file_to_sftp(
                        &local_path,
                        &sftp_host,
                        sftp_port,
                        &sftp_dir_path,
                        &name,
                    )
                    .await?;

                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        match remove_uploaded_source(&local_path) {
                            Ok(true) => {
                                links_kept += 1;
                                kept_paths.push(dest_raw.clone());
                            }
                            Err(e) => last_error = Some(e),
                            Ok(false) => {}
                        }
                    }
                    Ok(Some(dest_raw))
                }
                ("gdrive", "sftp") => {
                    let email = crate::locations::gdrive::account(&source_location)?;
                    let file_id = get_file_id_by_path(email, source_location.path()).await?;
                    let temp_path_str = download_file_to_temp(email, &file_id, &name).await?;
                    let local_path = PathBuf::from(&temp_path_str);

                    let (_, sftp_host, sftp_port, sftp_dir_path) =
                        crate::locations::sftp::parse_sftp_url(dest_location.raw())?;

                    let upload_result = crate::locations::sftp::upload_file_to_sftp(
                        &local_path,
                        &sftp_host,
                        sftp_port,
                        &sftp_dir_path,
                        &name,
                    )
                    .await;

                    let _ = fs::remove_file(&local_path);

                    let uploaded_name = upload_result?;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_raw))
                }
                ("sftp", "gdrive") => {
                    let (_, sftp_host, sftp_port, sftp_remote_path) =
                        crate::locations::sftp::parse_sftp_url(source_location.raw())?;

                    let temp_dir = std::env::temp_dir().join("marlin-sftp-paste");
                    tokio::fs::create_dir_all(&temp_dir)
                        .await
                        .map_err(|e| format!("Failed to create temp dir: {e}"))?;
                    let temp_path = temp_dir.join(format!("{}_{}", uuid::Uuid::new_v4(), name));

                    crate::locations::sftp::download_file_from_sftp(
                        &sftp_host,
                        sftp_port,
                        &sftp_remote_path,
                        &temp_path,
                    )
                    .await?;

                    let email = crate::locations::gdrive::account(&dest_location)?;
                    let folder_id = get_folder_id_by_path(email, dest_location.path()).await?;
                    let upload_result =
                        upload_file_to_gdrive(email, &temp_path, &folder_id, &name).await;

                    let _ = tokio::fs::remove_file(&temp_path).await;

                    upload_result?;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &name);
                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_raw))
                }
                #[cfg(not(target_os = "windows"))]
                ("smb", "sftp") => {
                    let from_authority = source_location
                        .authority()
                        .ok_or_else(|| "SMB source missing server".to_string())?;
                    let (smb_host, smb_share, smb_path) = crate::locations::smb::parse_smb_path(
                        from_authority,
                        source_location.path(),
                    )?;

                    let temp_dir = std::env::temp_dir().join("marlin-cross-paste");
                    tokio::fs::create_dir_all(&temp_dir)
                        .await
                        .map_err(|e| format!("Failed to create temp dir: {e}"))?;
                    let temp_path = temp_dir.join(format!("{}_{}", uuid::Uuid::new_v4(), name));

                    let temp_path_clone = temp_path.clone();
                    let smb_host_clone = smb_host.clone();
                    let smb_share_clone = smb_share.clone();
                    let smb_path_clone = smb_path.clone();
                    tokio::task::spawn_blocking(move || {
                        crate::locations::smb::download_file_from_smb(
                            &smb_host_clone,
                            &smb_share_clone,
                            &smb_path_clone,
                            &temp_path_clone,
                        )
                    })
                    .await
                    .map_err(|e| format!("Task failed: {e}"))??;

                    let (_, sftp_host, sftp_port, sftp_dir_path) =
                        crate::locations::sftp::parse_sftp_url(dest_location.raw())?;

                    let upload_result = crate::locations::sftp::upload_file_to_sftp(
                        &temp_path,
                        &sftp_host,
                        sftp_port,
                        &sftp_dir_path,
                        &name,
                    )
                    .await;

                    let _ = tokio::fs::remove_file(&temp_path).await;

                    let uploaded_name = upload_result?;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_raw))
                }
                #[cfg(not(target_os = "windows"))]
                ("sftp", "smb") => {
                    let (_, sftp_host, sftp_port, sftp_remote_path) =
                        crate::locations::sftp::parse_sftp_url(source_location.raw())?;

                    let temp_dir = std::env::temp_dir().join("marlin-cross-paste");
                    tokio::fs::create_dir_all(&temp_dir)
                        .await
                        .map_err(|e| format!("Failed to create temp dir: {e}"))?;
                    let temp_path = temp_dir.join(format!("{}_{}", uuid::Uuid::new_v4(), name));

                    crate::locations::sftp::download_file_from_sftp(
                        &sftp_host,
                        sftp_port,
                        &sftp_remote_path,
                        &temp_path,
                    )
                    .await?;

                    let dest_authority = dest_location
                        .authority()
                        .ok_or_else(|| "SMB destination missing server".to_string())?;
                    let (smb_host, smb_share, smb_dir_path) =
                        crate::locations::smb::parse_smb_path(
                            dest_authority,
                            dest_location.path(),
                        )?;

                    let name_clone = name.clone();
                    let temp_path_clone = temp_path.clone();
                    let upload_result = tokio::task::spawn_blocking(move || {
                        crate::locations::smb::upload_file_to_smb(
                            &temp_path_clone,
                            &smb_host,
                            &smb_share,
                            &smb_dir_path,
                            &name_clone,
                        )
                    })
                    .await
                    .map_err(|e| format!("Task failed: {e}"));

                    let _ = tokio::fs::remove_file(&temp_path).await;

                    let uploaded_name = upload_result??;
                    let dest_raw = join_dest_raw(&dest_scheme, &dest_dir_raw, &uploaded_name);
                    if is_cut {
                        let _ = source_provider.delete(&source_location).await;
                    }
                    Ok(Some(dest_raw))
                }
                _ => Err(
                    "Pasting across providers is not supported for these locations yet".to_string(),
                ),
            };

        match result {
            Ok(Some(p)) => pasted_paths.push(p),
            Ok(None) => skipped_count += 1,
            Err(e) => {
                skipped_count += 1;
                last_error = Some(e);
            }
        }

        completed += 1;
        emit_clipboard_progress_item(&app, None, completed, total_items, last_error.clone());
    }

    // Clean up: hide the conflict dialog if it was shown
    hide_conflict_window(&app);

    emit_clipboard_progress_finish(
        &app,
        operation_label,
        dest_dir_raw.clone(),
        completed,
        total_items,
        last_error.clone(),
    );

    Ok(PasteResult {
        pasted_paths,
        kept_paths,
        links_kept,
        skipped_count,
        error_message: last_error,
        cancelled,
    })
}

#[command]
pub async fn clipboard_paste_image_to_location(
    app: AppHandle,
    destination: LocationInput,
) -> Result<crate::clipboard::PasteImageResult, String> {
    use crate::clipboard::PasteImageResult;

    let (_, dest_location) = resolve_location(destination)?;
    let dest_scheme = dest_location.scheme().to_string();

    // Read PNG bytes from the OS clipboard (on a blocking thread).
    let image_bytes = tokio::task::spawn_blocking(crate::clipboard::get_clipboard_image)
        .await
        .map_err(|e| format!("Task failed: {e}"))??;

    let now = chrono::Local::now();
    let base_name = format!("Screenshot {}.png", now.format("%Y-%m-%d at %H-%M-%S"));

    let destination_label = if dest_scheme == "file" {
        dest_location.to_path_string()
    } else {
        dest_location.raw().to_string()
    };

    emit_clipboard_progress_update(
        &app,
        ClipboardProgressUpdatePayload {
            operation: Some("Pasting screenshot".to_string()),
            destination: Some(destination_label.clone()),
            current_item: Some(base_name.clone()),
            completed: 0,
            total: 1,
            finished: false,
            error: None,
        },
    );

    if dest_scheme == "file" {
        let dest_path = dest_location.to_path_string();
        let result = tokio::task::spawn_blocking(move || {
            crate::clipboard::paste_image(&dest_path, Some(&base_name))
        })
        .await
        .map_err(|e| format!("Task failed: {e}"))??;

        emit_clipboard_progress_update(
            &app,
            ClipboardProgressUpdatePayload {
                operation: None,
                destination: None,
                current_item: None,
                completed: 1,
                total: 1,
                finished: true,
                error: None,
            },
        );
        return Ok(result);
    }

    if dest_scheme == "gdrive" {
        let email = crate::locations::gdrive::account(&dest_location)?;
        let folder_id = get_folder_id_by_path(email, dest_location.path()).await?;

        // Ensure a unique name within the folder (Drive allows duplicates; we avoid them).
        let mut candidate = base_name.clone();
        let stem = std::path::Path::new(&base_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Screenshot");
        let ext = std::path::Path::new(&base_name)
            .extension()
            .and_then(|e| e.to_str());
        for i in 1..1000usize {
            if i == 1 {
                candidate = base_name.clone();
            } else if let Some(e) = ext {
                candidate = format!("{stem} ({i}).{e}");
            } else {
                candidate = format!("{stem} ({i})");
            }
            if !name_exists_in_folder(email, &folder_id, &candidate).await? {
                break;
            }
        }

        // Write to a temp file and upload (upload helper reads from disk).
        let temp_dir = std::env::temp_dir().join("marlin-clipboard-cache");
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("Failed to create temp directory: {e}"))?;
        let temp_path = temp_dir.join(format!("gdrive_upload_{}", uuid::Uuid::new_v4()));
        std::fs::write(&temp_path, &image_bytes)
            .map_err(|e| format!("Failed to write temp file: {e}"))?;

        upload_file_to_gdrive(email, &temp_path, &folder_id, &candidate).await?;

        // Best-effort cleanup
        let _ = std::fs::remove_file(&temp_path);

        let dest_raw = if dest_location.raw().ends_with('/') {
            format!("{}{}", dest_location.raw(), candidate)
        } else {
            format!("{}/{}", dest_location.raw(), candidate)
        };

        let result = PasteImageResult { path: dest_raw };
        emit_clipboard_progress_update(
            &app,
            ClipboardProgressUpdatePayload {
                operation: None,
                destination: None,
                current_item: None,
                completed: 1,
                total: 1,
                finished: true,
                error: None,
            },
        );
        return Ok(result);
    }

    #[cfg(not(target_os = "windows"))]
    if dest_scheme == "smb" {
        let dest_authority = dest_location
            .authority()
            .ok_or_else(|| "SMB destination missing server".to_string())?;
        let (hostname, share, dir_path) =
            crate::locations::smb::parse_smb_path(dest_authority, dest_location.path())?;

        // The main app talks to SMB through the sidecar; it must never link pavao or
        // libsmbclient directly. Write the clipboard image to a temporary local file
        // and reuse the same collision-safe upload path as regular file pastes.
        let temp_dir = std::env::temp_dir().join("marlin-clipboard-cache");
        tokio::fs::create_dir_all(&temp_dir)
            .await
            .map_err(|e| format!("Failed to create temp directory: {e}"))?;
        let temp_path = temp_dir.join(format!("smb_upload_{}.png", uuid::Uuid::new_v4()));
        tokio::fs::write(&temp_path, &image_bytes)
            .await
            .map_err(|e| format!("Failed to write temp file: {e}"))?;

        let temp_path_for_upload = temp_path.clone();
        let base_name_for_upload = base_name.clone();
        let upload_result = tokio::task::spawn_blocking(move || {
            crate::locations::smb::upload_file_to_smb(
                &temp_path_for_upload,
                &hostname,
                &share,
                &dir_path,
                &base_name_for_upload,
            )
        })
        .await
        .map_err(|e| format!("Task failed: {e}"));

        let _ = tokio::fs::remove_file(&temp_path).await;
        let candidate_name = upload_result??;

        let dest_raw = if dest_location.raw().ends_with('/') {
            format!("{}{}", dest_location.raw(), candidate_name)
        } else {
            format!("{}/{}", dest_location.raw(), candidate_name)
        };
        let result = PasteImageResult { path: dest_raw };
        emit_clipboard_progress_update(
            &app,
            ClipboardProgressUpdatePayload {
                operation: None,
                destination: None,
                current_item: None,
                completed: 1,
                total: 1,
                finished: true,
                error: None,
            },
        );
        return Ok(result);
    }

    if dest_scheme == "sftp" {
        let (_, sftp_host, sftp_port, sftp_dir_path) =
            crate::locations::sftp::parse_sftp_url(dest_location.raw())?;

        // Write image to temp file
        let temp_dir = std::env::temp_dir().join("marlin-clipboard-cache");
        std::fs::create_dir_all(&temp_dir)
            .map_err(|e| format!("Failed to create temp directory: {e}"))?;
        let temp_path = temp_dir.join(format!("sftp_upload_{}", uuid::Uuid::new_v4()));
        std::fs::write(&temp_path, &image_bytes)
            .map_err(|e| format!("Failed to write temp file: {e}"))?;

        let uploaded_name = crate::locations::sftp::upload_file_to_sftp(
            &temp_path,
            &sftp_host,
            sftp_port,
            &sftp_dir_path,
            &base_name,
        )
        .await;

        let _ = std::fs::remove_file(&temp_path);

        let uploaded_name = uploaded_name?;

        let dest_raw = if dest_location.raw().ends_with('/') {
            format!("{}{}", dest_location.raw(), uploaded_name)
        } else {
            format!("{}/{}", dest_location.raw(), uploaded_name)
        };
        let result = PasteImageResult { path: dest_raw };
        emit_clipboard_progress_update(
            &app,
            ClipboardProgressUpdatePayload {
                operation: None,
                destination: None,
                current_item: None,
                completed: 1,
                total: 1,
                finished: true,
                error: None,
            },
        );
        return Ok(result);
    }

    let error = format!(
        "Screenshot paste is not supported for destination scheme: {}",
        dest_scheme
    );
    emit_clipboard_progress_update(
        &app,
        ClipboardProgressUpdatePayload {
            operation: None,
            destination: None,
            current_item: None,
            completed: 1,
            total: 1,
            finished: true,
            error: Some(error.clone()),
        },
    );
    Err(error)
}

fn allocate_destination_folder(destination_root: &Path, base_name: &str) -> Result<String, String> {
    let trimmed = base_name.trim();
    let base = if trimmed.is_empty() {
        "Archive"
    } else {
        trimmed
    };
    let mut candidate = base.to_string();
    let mut counter: u32 = 2;

    loop {
        let attempt_path = destination_root.join(&candidate);
        if !attempt_path.exists() {
            return Ok(candidate);
        }

        candidate = format!("{base} ({counter})");
        counter += 1;

        if counter > 10_000 {
            return Err("Unable to allocate unique folder name for extracted archive".to_string());
        }
    }
}

fn extract_zip_contents<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    target_dir: &Path,
    mut on_entry: impl FnMut(&str),
) -> Result<(), String> {
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|err| format!("Failed to read archive entry {index}: {err}"))?;

        let enclosed_path = match entry.enclosed_name() {
            Some(path) => path.to_path_buf(),
            None => {
                warn!(
                    "Skipping archive entry {name:?} due to invalid path",
                    name = entry.name()
                );
                continue;
            }
        };

        let out_path = target_dir.join(&enclosed_path);

        let entry_name = enclosed_path.to_string_lossy().to_string();

        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|err| {
                format!("Failed to create directory {}: {}", out_path.display(), err)
            })?;
            #[cfg(target_family = "unix")]
            if let Some(mode) = entry.unix_mode() {
                if let Err(err) = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode)) {
                    warn!(
                        "Failed to set permissions on {}: {}",
                        out_path.display(),
                        err
                    );
                }
            }
            continue;
        }

        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                format!("Failed to create directory {}: {}", parent.display(), err)
            })?;
        }

        let mut outfile = fs::File::create(&out_path)
            .map_err(|err| format!("Failed to create file {}: {}", out_path.display(), err))?;

        std::io::copy(&mut entry, &mut outfile)
            .map_err(|err| format!("Failed to write file {}: {}", out_path.display(), err))?;

        #[cfg(target_family = "unix")]
        if let Some(mode) = entry.unix_mode() {
            if let Err(err) = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode)) {
                warn!(
                    "Failed to set permissions on {}: {}",
                    out_path.display(),
                    err
                );
            }
        }
        on_entry(&entry_name);
    }

    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum ArchiveFormat {
    Zip,
    Rar,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
}

impl ArchiveFormat {
    fn as_str(&self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::Rar => "rar",
            ArchiveFormat::Tar => "tar",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarBz2 => "tar.bz2",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::TarZst => "tar.zst",
        }
    }
}

fn archive_format_from_hint(hint: &str) -> Option<ArchiveFormat> {
    match hint.to_lowercase().as_str() {
        "zip" => Some(ArchiveFormat::Zip),
        "rar" => Some(ArchiveFormat::Rar),
        "tar" => Some(ArchiveFormat::Tar),
        "tar.gz" => Some(ArchiveFormat::TarGz),
        "tar.bz2" => Some(ArchiveFormat::TarBz2),
        "tar.xz" => Some(ArchiveFormat::TarXz),
        "tar.zst" => Some(ArchiveFormat::TarZst),
        _ => None,
    }
}

fn infer_archive_format_from_name(name: &str) -> Option<ArchiveFormat> {
    let lower = name.to_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") || lower.ends_with(".tbz") {
        Some(ArchiveFormat::TarBz2)
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        Some(ArchiveFormat::TarXz)
    } else if lower.ends_with(".tar.zst") || lower.ends_with(".tzst") {
        Some(ArchiveFormat::TarZst)
    } else if lower.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else if lower.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if lower.ends_with(".rar") {
        Some(ArchiveFormat::Rar)
    } else {
        None
    }
}

fn determine_archive_format(
    path: &Path,
    format_hint: Option<&str>,
) -> Result<ArchiveFormat, String> {
    if let Some(hint) = format_hint.and_then(archive_format_from_hint) {
        return Ok(hint);
    }

    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Unable to determine archive file name".to_string())?;

    infer_archive_format_from_name(name)
        .ok_or_else(|| format!("Unsupported archive format for {}", path.to_string_lossy()))
}

fn extract_tar_from_reader<R: Read>(
    reader: R,
    target_dir: &Path,
    mut on_entry: impl FnMut(&str),
) -> Result<(), String> {
    let mut archive = TarArchive::new(reader);
    let entries = archive
        .entries()
        .map_err(|err| format!("Failed to iterate TAR entries: {}", err))?;

    for entry_result in entries {
        let mut entry = entry_result.map_err(|err| format!("Failed to read TAR entry: {}", err))?;
        let entry_path = entry
            .path()
            .map_err(|err| format!("Failed to resolve TAR entry path: {}", err))?;

        let entry_name = entry_path.to_string_lossy().to_string();
        entry
            .unpack_in(target_dir)
            .map_err(|err| format!("Failed to unpack TAR entry {}: {}", entry_name, err))?;

        on_entry(&entry_name);
    }

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn extract_rar_contents(
    archive_path: &Path,
    target_dir: &Path,
    mut on_entry: impl FnMut(&str),
) -> Result<(), String> {
    let describe = |err: UnrarError, otherwise: String| match err.code {
        RarCode::MissingPassword | RarCode::BadPassword => "This archive is password-protected. \
             Password-protected RAR archives are not yet supported."
            .to_string(),
        _ => otherwise,
    };

    let mut current_archive = RarArchive::new(archive_path)
        .open_for_processing()
        .map_err(|err| {
            if err.code == RarCode::BadArchive {
                format!(
                    "The RAR archive appears to be corrupted: {}",
                    archive_path.display()
                )
            } else {
                let otherwise = format!(
                    "Failed to open RAR archive {}: {}",
                    archive_path.display(),
                    err
                );
                describe(err, otherwise)
            }
        })?;

    // The name cannot tell: `report.2024.rar` reads like a volume and is not one.
    if current_archive.volume_info() == VolumeInfo::Subsequent {
        return Err(format!(
            "Multi-volume RAR archive detected. Please extract starting from the first part: {}",
            RarArchive::new(archive_path).first_part().display()
        ));
    }

    loop {
        match current_archive.read_header() {
            Ok(Some(header)) => {
                let entry = header.entry();
                let entry_name = entry.filename.to_string_lossy().to_string();

                // Path traversal protection: check for dangerous path components
                let entry_path = Path::new(&entry_name);
                for component in entry_path.components() {
                    match component {
                        std::path::Component::ParentDir => {
                            return Err(format!(
                                "Refusing to extract entry with path traversal: {}",
                                entry_name
                            ));
                        }
                        std::path::Component::Prefix(_) => {
                            return Err(format!(
                                "Refusing to extract entry with absolute path: {}",
                                entry_name
                            ));
                        }
                        _ => {}
                    }
                }
                if entry_path.is_absolute() {
                    return Err(format!(
                        "Refusing to extract entry with absolute path: {}",
                        entry_name
                    ));
                }

                on_entry(&entry_name);

                current_archive = header.extract_with_base(target_dir).map_err(|err| {
                    let otherwise = format!("Failed to extract RAR entry {}: {}", entry_name, err);
                    describe(err, otherwise)
                })?;
            }
            Ok(None) => break,
            Err(err) => {
                let otherwise = format!(
                    "Failed to read RAR header in {}: {}",
                    archive_path.display(),
                    err
                );
                return Err(describe(err, otherwise));
            }
        }
    }

    Ok(())
}

fn create_tar_reader(
    archive_format: ArchiveFormat,
    archive_path: &Path,
) -> Result<Box<dyn Read>, String> {
    let file = fs::File::open(archive_path)
        .map_err(|err| format!("Failed to open archive {}: {}", archive_path.display(), err))?;

    let reader: Box<dyn Read> = match archive_format {
        ArchiveFormat::Tar => Box::new(file),
        ArchiveFormat::TarGz => Box::new(GzDecoder::new(file)),
        ArchiveFormat::TarBz2 => Box::new(BzDecoder::new(file)),
        ArchiveFormat::TarXz => Box::new(XzDecoder::new(file)),
        ArchiveFormat::TarZst => {
            let decoder = ZstdDecoder::new(file).map_err(|err| {
                format!("Failed to read archive {}: {}", archive_path.display(), err)
            })?;
            Box::new(decoder)
        }
        ArchiveFormat::Zip | ArchiveFormat::Rar => unreachable!(),
    };

    Ok(reader)
}

fn derive_folder_base_name(path: &Path, format: ArchiveFormat) -> Result<String, String> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Unable to derive folder name from archive".to_string())?;
    let lower = name.to_lowercase();

    let patterns: &[&str] = match format {
        ArchiveFormat::Zip => &[".zip"],
        ArchiveFormat::Rar => &[".rar"],
        ArchiveFormat::Tar => &[".tar"],
        ArchiveFormat::TarGz => &[".tar.gz", ".tgz"],
        ArchiveFormat::TarBz2 => &[".tar.bz2", ".tbz2", ".tbz"],
        ArchiveFormat::TarXz => &[".tar.xz", ".txz"],
        ArchiveFormat::TarZst => &[".tar.zst", ".tzst"],
    };

    for pattern in patterns {
        if lower.ends_with(pattern) && name.len() > pattern.len() {
            let end = name.len() - pattern.len();
            return Ok(name[..end].to_string());
        }
    }

    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    Ok(stem.to_string())
}

fn emit_archive_progress_update(
    app: &AppHandle,
    archive_name: &str,
    entry_name: Option<&str>,
    format: ArchiveFormat,
    finished: bool,
) {
    let payload = ArchiveProgressUpdatePayload {
        archive_name: archive_name.to_string(),
        entry_name: entry_name.map(|s| s.to_string()),
        format: format.as_str().to_string(),
        finished,
    };

    if let Err(err) = app.emit(ARCHIVE_PROGRESS_UPDATE_EVENT, payload) {
        warn!("Failed to emit archive progress update: {err}");
    }
}

fn cleanup_directory(path: &Path) {
    if let Err(err) = fs::remove_dir_all(path) {
        if path.exists() {
            warn!(
                "Failed to remove extraction directory {}: {}",
                path.display(),
                err
            );
        }
    }
}

fn is_junk_name(name: &str) -> bool {
    name.eq_ignore_ascii_case(".ds_store")
        || name.eq_ignore_ascii_case("__macosx")
        || name.eq_ignore_ascii_case("thumbs.db")
}

fn is_reserved_device_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_zip_name(input: &str) -> String {
    const INVALID_CHARS: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

    let base = Path::new(input.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");

    let mut cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_control() || ch == '/' || ch == '\\' || INVALID_CHARS.contains(&ch) {
                '_'
            } else {
                ch
            }
        })
        .collect();

    cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        cleaned = "Archive".to_string();
    }

    let lower = cleaned.to_lowercase();
    let (stem_raw, ext) = if lower.ends_with(".zip") {
        let stem = cleaned[..cleaned.len().saturating_sub(4)].to_string();
        (stem, ".zip")
    } else {
        (cleaned, ".zip")
    };

    let mut stem = stem_raw.trim().trim_end_matches([' ', '.']).to_string();
    stem = stem.trim_start_matches('.').to_string();
    if stem.is_empty() {
        stem = "Archive".to_string();
    }
    if is_reserved_device_name(&stem) {
        stem = format!("{stem}_archive");
    }

    format!("{stem}{ext}")
}

fn zip_entry_name_from_path(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("Empty zip entry path".to_string());
    }

    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                return Err("Refusing to add zip entry with '..'".to_string());
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err("Refusing to add absolute zip entry path".to_string());
            }
            _ => {}
        }
    }

    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.is_empty() {
        return Err("Empty zip entry path".to_string());
    }

    Ok(normalized)
}

fn ensure_safe_zip_entry_name(raw: &str) -> Result<String, String> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() {
        return Err("Empty zip entry path".to_string());
    }
    for segment in trimmed.split('/') {
        if segment == ".." {
            return Err("Refusing to add zip entry with '..'".to_string());
        }
    }
    Ok(trimmed.to_string())
}

fn special_file_zip_error(path: &Path) -> String {
    format!(
        "Cannot compress {} because it is a special file",
        path.display()
    )
}

#[derive(Debug, Clone)]
struct LocalZipEntry {
    source_path: PathBuf,
    zip_path: String,
    expected_identity: Option<(u64, u64)>,
}

impl LocalZipEntry {
    fn open_regular_file(&self) -> Result<fs::File, String> {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // A link or pipe can replace the file between the walk and this open.
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }

        // Allow a write lease to break (45s by default on Linux, 60s on macOS).
        const LEASE_BREAK_WAIT: Duration = Duration::from_secs(61);
        let started = Instant::now();
        let file = loop {
            match options.open(&self.source_path) {
                Err(err)
                    if cfg!(unix)
                        && err.kind() == ErrorKind::WouldBlock
                        && started.elapsed() < LEASE_BREAK_WAIT =>
                {
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => break result,
            }
        }
        .map_err(|err| format!("Failed to open {}: {}", self.source_path.display(), err))?;
        let metadata = file
            .metadata()
            .map_err(|err| format!("Failed to inspect {}: {}", self.source_path.display(), err))?;
        if !metadata.is_file() {
            return Err(special_file_zip_error(&self.source_path));
        }
        if self.expected_identity.is_some() && file_identity(&metadata) != self.expected_identity {
            return Err(format!(
                "Cannot compress {} because it changed before it was opened",
                self.source_path.display()
            ));
        }
        Ok(file)
    }
}

#[derive(Debug, Clone)]
struct RemoteZipEntry {
    source_path: String,
    zip_path: String,
    name: String,
    remote_id: Option<String>,
}

fn numbered_name_variant(name: &str, index: usize) -> String {
    if index <= 1 {
        return name.to_string();
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|s| s.to_str());
    if let Some(ext) = ext {
        format!("{stem} ({index}).{ext}")
    } else {
        format!("{stem} ({index})")
    }
}

fn collect_local_zip_entries(
    roots: &[PathBuf],
    strip_root: bool,
) -> Result<(Vec<LocalZipEntry>, Vec<String>), String> {
    let mut file_entries = Vec::new();
    let mut all_dirs: Vec<String> = Vec::new();
    let mut non_empty_dirs: HashSet<String> = HashSet::new();

    for root in roots {
        let root_name = root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("Unable to determine name for {}", root.display()))?;

        if is_junk_name(root_name) {
            continue;
        }

        let root_is_dir = root.is_dir();
        let strip_this_root = strip_root && root_is_dir;
        let base = if strip_this_root {
            root.as_path()
        } else {
            root.parent().unwrap_or(root.as_path())
        };
        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !is_junk_name(&entry.file_name().to_string_lossy()));

        for entry in walker {
            let entry = entry
                .map_err(|err| format!("Failed to walk {}", format_walkdir_error(&err, root)))?;

            let file_type = entry.file_type();
            let is_dir =
                file_type.is_dir() || (entry.depth() == 0 && file_type.is_symlink() && root_is_dir);
            if file_type.is_symlink() && !is_dir {
                continue;
            }
            if !is_dir && !file_type.is_file() {
                return Err(special_file_zip_error(entry.path()));
            }

            let rel = entry
                .path()
                .strip_prefix(base)
                .map_err(|_| "Failed to compute zip entry path".to_string())?;

            if strip_this_root && rel.as_os_str().is_empty() {
                continue;
            }

            let zip_path = zip_entry_name_from_path(rel)?;

            if let Some(parent) = Path::new(&zip_path).parent() {
                let parent_str = parent.to_string_lossy().replace('\\', "/");
                if !parent_str.is_empty() {
                    non_empty_dirs.insert(parent_str);
                }
            }

            if is_dir {
                all_dirs.push(zip_path);
            } else {
                #[cfg(unix)]
                let expected_identity = {
                    let metadata = fs::symlink_metadata(entry.path()).map_err(|err| {
                        format!("Failed to inspect {}: {}", entry.path().display(), err)
                    })?;
                    file_identity(&metadata)
                };
                #[cfg(not(unix))]
                let expected_identity = None;

                file_entries.push(LocalZipEntry {
                    source_path: entry.path().to_path_buf(),
                    zip_path,
                    expected_identity,
                });
            }
        }
    }

    let empty_dirs = all_dirs
        .into_iter()
        .filter(|dir| !non_empty_dirs.contains(dir))
        .collect();

    Ok((file_entries, empty_dirs))
}

async fn collect_remote_zip_entries(
    provider: &crate::locations::ProviderRef,
    roots: Vec<Location>,
    strip_root: bool,
) -> Result<(Vec<RemoteZipEntry>, Vec<String>), String> {
    let mut file_entries = Vec::new();
    let mut all_dirs: Vec<String> = Vec::new();
    let mut non_empty_dirs: HashSet<String> = HashSet::new();

    let mut stack: Vec<(Location, String)> = Vec::new();

    let strip_single_root = strip_root && roots.len() == 1;
    for root in roots {
        let metadata = provider.get_file_metadata(&root).await?;
        if is_junk_name(&metadata.name) {
            continue;
        }

        let root_rel = ensure_safe_zip_entry_name(&metadata.name)?;
        if metadata.is_directory {
            if strip_single_root {
                stack.push((root, String::new()));
            } else {
                all_dirs.push(root_rel.clone());
                stack.push((root, root_rel));
            }
        } else {
            file_entries.push(RemoteZipEntry {
                source_path: metadata.path,
                zip_path: root_rel,
                name: metadata.name,
                remote_id: metadata.remote_id,
            });
        }
    }

    while let Some((dir_location, dir_rel)) = stack.pop() {
        let listing = provider.read_directory(&dir_location).await?;
        let mut has_children = false;

        for entry in listing.entries {
            if is_junk_name(&entry.name) {
                continue;
            }

            let rel_path_raw = if dir_rel.is_empty() {
                entry.name.clone()
            } else {
                format!("{dir_rel}/{}", entry.name)
            };
            let rel_path = ensure_safe_zip_entry_name(&rel_path_raw)?;

            if entry.is_directory {
                all_dirs.push(rel_path.clone());
                let entry_location = LocationInput::Raw(entry.path.clone()).into_location()?;
                stack.push((entry_location, rel_path));
                has_children = true;
            } else {
                file_entries.push(RemoteZipEntry {
                    source_path: entry.path.clone(),
                    zip_path: rel_path,
                    name: entry.name,
                    remote_id: entry.remote_id,
                });
                has_children = true;
            }
        }

        if has_children {
            non_empty_dirs.insert(dir_rel);
        }
    }

    let empty_dirs = all_dirs
        .into_iter()
        .filter(|dir| !non_empty_dirs.contains(dir))
        .collect();

    Ok((file_entries, empty_dirs))
}

fn write_zip_from_local_entries(
    app: &AppHandle,
    archive_name: &str,
    output_path: &Path,
    entries: &[LocalZipEntry],
    empty_dirs: &[String],
) -> Result<(), String> {
    let file = fs::File::create(output_path)
        .map_err(|err| format!("Failed to create zip file: {}", err))?;
    let mut zip = ZipWriter::new(file);

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for dir in empty_dirs {
        let dir_name = if dir.ends_with('/') {
            dir.clone()
        } else {
            format!("{dir}/")
        };
        zip.add_directory(dir_name, options)
            .map_err(|err| format!("Failed to add directory to zip: {}", err))?;
    }

    let total = entries.len();
    let emit_progress = total >= COMPRESS_PROGRESS_ENTRY_THRESHOLD;
    let mut completed = 0usize;

    if emit_progress {
        emit_compress_progress_update(
            app,
            CompressProgressPayload {
                archive_name: archive_name.to_string(),
                entry_name: None,
                completed,
                total,
                finished: false,
                error: None,
            },
        );
    }

    for entry in entries {
        let mut src = entry.open_regular_file()?;
        zip.start_file(&entry.zip_path, options)
            .map_err(|err| format!("Failed to add zip entry: {}", err))?;
        std::io::copy(&mut src, &mut zip)
            .map_err(|err| format!("Failed to write zip entry: {}", err))?;

        completed += 1;
        if emit_progress {
            emit_compress_progress_update(
                app,
                CompressProgressPayload {
                    archive_name: archive_name.to_string(),
                    entry_name: Some(entry.zip_path.clone()),
                    completed,
                    total,
                    finished: false,
                    error: None,
                },
            );
        }
    }

    zip.finish()
        .map_err(|err| format!("Failed to finalize zip: {}", err))?;

    if emit_progress {
        emit_compress_progress_update(
            app,
            CompressProgressPayload {
                archive_name: archive_name.to_string(),
                entry_name: None,
                completed,
                total,
                finished: true,
                error: None,
            },
        );
    }

    Ok(())
}

fn write_zip_from_smb_entries(
    app: &AppHandle,
    archive_name: &str,
    output_path: &Path,
    entries: &[RemoteZipEntry],
    empty_dirs: &[String],
) -> Result<(), String> {
    let file = fs::File::create(output_path)
        .map_err(|err| format!("Failed to create zip file: {}", err))?;
    let mut zip = ZipWriter::new(file);

    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    for dir in empty_dirs {
        let dir_name = if dir.ends_with('/') {
            dir.clone()
        } else {
            format!("{dir}/")
        };
        zip.add_directory(dir_name, options)
            .map_err(|err| format!("Failed to add directory to zip: {}", err))?;
    }

    let total = entries.len();
    let emit_progress = total >= COMPRESS_PROGRESS_ENTRY_THRESHOLD;
    let mut completed = 0usize;

    if emit_progress {
        emit_compress_progress_update(
            app,
            CompressProgressPayload {
                archive_name: archive_name.to_string(),
                entry_name: None,
                completed,
                total,
                finished: false,
                error: None,
            },
        );
    }

    for entry in entries {
        let temp_path =
            crate::thumbnails::generators::smb::download_smb_file_sync(&entry.source_path)?;

        // Use a closure to ensure temp file cleanup on all paths
        let mut add_to_zip = || -> Result<(), String> {
            zip.start_file(&entry.zip_path, options)
                .map_err(|err| format!("Failed to add zip entry: {}", err))?;
            let mut src = fs::File::open(&temp_path)
                .map_err(|err| format!("Failed to open temp file: {}", err))?;
            std::io::copy(&mut src, &mut zip)
                .map_err(|err| format!("Failed to write zip entry: {}", err))?;
            Ok(())
        };

        let result = add_to_zip();
        let _ = crate::locations::remove_temp_copy(&temp_path);
        result?;

        completed += 1;
        if emit_progress {
            emit_compress_progress_update(
                app,
                CompressProgressPayload {
                    archive_name: archive_name.to_string(),
                    entry_name: Some(entry.zip_path.clone()),
                    completed,
                    total,
                    finished: false,
                    error: None,
                },
            );
        }
    }

    zip.finish()
        .map_err(|err| format!("Failed to finalize zip: {}", err))?;

    if emit_progress {
        emit_compress_progress_update(
            app,
            CompressProgressPayload {
                archive_name: archive_name.to_string(),
                entry_name: None,
                completed,
                total,
                finished: true,
                error: None,
            },
        );
    }

    Ok(())
}

#[command]
pub async fn extract_archive(
    app: AppHandle,
    archive_path: String,
    destination_dir: String,
    format_hint: Option<String>,
    create_subfolder: Option<bool>,
) -> Result<ExtractArchiveResponse, String> {
    let expanded_archive = expand_path(&archive_path)?;
    let expanded_destination = expand_path(&destination_dir)?;

    let archive_path = PathBuf::from(&expanded_archive);
    if !archive_path.exists() {
        return Err("Archive path does not exist".to_string());
    }
    if !archive_path.is_file() {
        return Err("Archive path is not a file".to_string());
    }

    let destination_root = PathBuf::from(&expanded_destination);
    if !destination_root.exists() {
        return Err("Destination directory does not exist".to_string());
    }
    if !destination_root.is_dir() {
        return Err("Destination path is not a directory".to_string());
    }

    let archive_format = determine_archive_format(&archive_path, format_hint.as_deref())?;
    let base_name = derive_folder_base_name(&archive_path, archive_format)?;
    let create_subfolder = create_subfolder.unwrap_or(true);
    let allocated_folder = if create_subfolder {
        Some(allocate_destination_folder(&destination_root, &base_name)?)
    } else {
        None
    };

    let archive_for_task = archive_path.clone();
    let destination_for_task = destination_root.clone();
    let folder_name_for_task = allocated_folder.clone();
    let app_handle = app.clone();
    let archive_name = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| base_name.clone());
    let archive_name_for_task = archive_name.clone();

    info!(
        "extract_archive requested: {} -> {} (format: {})",
        archive_path.display(),
        destination_root.display(),
        archive_format.as_str()
    );

    emit_archive_progress_update(&app, &archive_name, None, archive_format, false);

    let extracted_path =
        tauri::async_runtime::spawn_blocking(move || -> Result<PathBuf, String> {
            let archive_name = archive_name_for_task;
            let target_dir = if let Some(folder) = &folder_name_for_task {
                destination_for_task.join(folder)
            } else {
                destination_for_task.clone()
            };

            if let Some(_) = &folder_name_for_task {
                fs::create_dir(&target_dir).map_err(|err| {
                    format!(
                        "Failed to create extraction directory {}: {}",
                        target_dir.display(),
                        err
                    )
                })?;
            }
            let should_cleanup = folder_name_for_task.is_some();

            match archive_format {
                ArchiveFormat::Zip => {
                    let native_result = (|| -> Result<(), String> {
                        let file = fs::File::open(&archive_for_task).map_err(|err| {
                            format!(
                                "Failed to open archive {}: {}",
                                archive_for_task.display(),
                                err
                            )
                        })?;

                        let mut zip_archive = ZipArchive::new(file).map_err(|err| {
                            format!(
                                "Failed to read archive {}: {}",
                                archive_for_task.display(),
                                err
                            )
                        })?;

                        extract_zip_contents(&mut zip_archive, &target_dir, |entry_name| {
                            emit_archive_progress_update(
                                &app_handle,
                                &archive_name,
                                Some(entry_name),
                                archive_format,
                                false,
                            );
                        })
                    })();

                    native_result.map_err(|err| {
                        if should_cleanup {
                            cleanup_directory(&target_dir);
                        }
                        err
                    })?;

                    info!(
                        "ZIP extraction succeeded for {} into {}",
                        archive_for_task.display(),
                        target_dir.display()
                    );
                    Ok(target_dir)
                }
                #[cfg(target_os = "windows")]
                ArchiveFormat::Rar => {
                    if should_cleanup {
                        cleanup_directory(&target_dir);
                    }
                    Err("RAR archives are not supported on Windows".to_string())
                }
                #[cfg(not(target_os = "windows"))]
                ArchiveFormat::Rar => {
                    extract_rar_contents(&archive_for_task, &target_dir, |entry_name| {
                        emit_archive_progress_update(
                            &app_handle,
                            &archive_name,
                            Some(entry_name),
                            archive_format,
                            false,
                        );
                    })
                    .map_err(|err| {
                        if should_cleanup {
                            cleanup_directory(&target_dir);
                        }
                        err
                    })?;

                    info!(
                        "RAR extraction succeeded for {} into {}",
                        archive_for_task.display(),
                        target_dir.display()
                    );
                    Ok(target_dir)
                }
                ArchiveFormat::Tar
                | ArchiveFormat::TarGz
                | ArchiveFormat::TarBz2
                | ArchiveFormat::TarXz
                | ArchiveFormat::TarZst => {
                    let extraction_result = (|| -> Result<(), String> {
                        let reader = create_tar_reader(archive_format, &archive_for_task)?;
                        extract_tar_from_reader(reader, &target_dir, |entry_name| {
                            emit_archive_progress_update(
                                &app_handle,
                                &archive_name,
                                Some(entry_name),
                                archive_format,
                                false,
                            );
                        })
                    })();

                    extraction_result.map_err(|err| {
                        if should_cleanup {
                            cleanup_directory(&target_dir);
                        }
                        err
                    })?;

                    info!(
                        "{} extraction succeeded for {} into {}",
                        archive_format.as_str().to_uppercase(),
                        archive_for_task.display(),
                        target_dir.display()
                    );
                    Ok(target_dir)
                }
            }
        })
        .await
        .map_err(|err| format!("Failed to join archive extraction task: {}", err))??;

    info!(
        "Extraction complete for {} -> {} (format: {})",
        archive_path.display(),
        extracted_path.display(),
        archive_format.as_str()
    );

    emit_archive_progress_update(&app, &archive_name, None, archive_format, true);

    Ok(ExtractArchiveResponse {
        folder_path: extracted_path.to_string_lossy().to_string(),
        format: archive_format.as_str().to_string(),
    })
}

/// Extract a single archive entry (archive:// URI) to a temporary location and return the path.
#[command]
pub async fn extract_archive_entry_to_temp(archive_uri: String) -> Result<String, String> {
    let temp_path = crate::locations::archive::extract_archive_entry_to_temp(&archive_uri).await?;
    Ok(temp_path.to_string_lossy().to_string())
}

#[command]
pub async fn compress_to_zip(
    app: AppHandle,
    source_paths: Vec<LocationInput>,
    destination_dir: LocationInput,
    suggested_name: String,
) -> Result<CompressToZipResponse, String> {
    if source_paths.is_empty() {
        return Err("No source paths provided".to_string());
    }

    let (dest_provider, dest_location) = resolve_location(destination_dir)?;
    let dest_scheme = dest_location.scheme().to_string();
    let dest_authority = dest_location.authority().map(|s| s.to_string());

    let mut source_locations: Vec<Location> = Vec::new();
    let mut scheme: Option<String> = None;
    let mut authority: Option<String> = None;

    for input in source_paths {
        let (_, location) = resolve_location(input)?;
        if scheme.is_none() {
            scheme = Some(location.scheme().to_string());
        }
        if scheme.as_deref() != Some(location.scheme()) {
            return Err("Cannot compress items from multiple providers".to_string());
        }
        if let Some(auth) = location.authority() {
            if let Some(existing) = authority.as_deref() {
                if existing != auth {
                    return Err("Cannot compress across different accounts or servers".to_string());
                }
            } else {
                authority = Some(auth.to_string());
            }
        } else if authority.is_some() {
            return Err("Cannot compress across different accounts or servers".to_string());
        }
        source_locations.push(location);
    }

    let scheme = scheme.unwrap_or_else(|| "file".to_string());
    if dest_scheme != scheme {
        return Err("Destination must use the same provider as the selection".to_string());
    }

    if matches!(scheme.as_str(), "gdrive" | "smb") {
        if dest_authority != authority {
            return Err("Destination must be on the same account or server".to_string());
        }
    }

    let capabilities = dest_provider.capabilities(&dest_location);
    if !capabilities.can_write {
        return Err("Destination does not support writing".to_string());
    }

    let sanitized_name = sanitize_zip_name(&suggested_name);

    match scheme.as_str() {
        "file" => {
            let dest_raw = dest_location.to_path_string();
            let dest_path = expand_path(&dest_raw)?;
            if !dest_path.exists() {
                return Err("Destination directory does not exist".to_string());
            }
            if !dest_path.is_dir() {
                return Err("Destination path is not a directory".to_string());
            }

            let mut sources: Vec<PathBuf> = Vec::new();
            for location in &source_locations {
                let raw = location.to_path_string();
                let expanded = expand_path(&raw)?;
                let path = PathBuf::from(&expanded);
                if !path.exists() {
                    return Err(format!("Source path does not exist: {}", raw));
                }
                sources.push(path);
            }
            let strip_root =
                sources.len() == 1 && sources.first().map(|p| p.is_dir()).unwrap_or(false);

            let final_path = allocate_unique_path(&dest_path, &sanitized_name, None)?;
            let archive_name = final_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&sanitized_name)
                .to_string();
            let temp_path = dest_path.join(format!(".marlin-zip-{}.tmp", Uuid::new_v4()));

            let app_handle = app.clone();
            let sources_for_task = sources.clone();
            let temp_path_for_task = temp_path.clone();
            let final_path_for_task = final_path.clone();
            let archive_name_for_task = archive_name.clone();

            let strip_root_for_task = strip_root;
            let created_path =
                tauri::async_runtime::spawn_blocking(move || -> Result<PathBuf, String> {
                    let (entries, empty_dirs) =
                        collect_local_zip_entries(&sources_for_task, strip_root_for_task)?;
                    if entries.is_empty() && empty_dirs.is_empty() && !strip_root_for_task {
                        return Err("No files to compress".to_string());
                    }
                    let emit_progress = entries.len() >= COMPRESS_PROGRESS_ENTRY_THRESHOLD;
                    let write_result = write_zip_from_local_entries(
                        &app_handle,
                        &archive_name_for_task,
                        &temp_path_for_task,
                        &entries,
                        &empty_dirs,
                    );
                    if let Err(err) = write_result {
                        if emit_progress {
                            emit_compress_progress_update(
                                &app_handle,
                                CompressProgressPayload {
                                    archive_name: archive_name_for_task.clone(),
                                    entry_name: None,
                                    completed: 0,
                                    total: entries.len(),
                                    finished: true,
                                    error: Some(err.clone()),
                                },
                            );
                        }
                        let _ = fs::remove_file(&temp_path_for_task);
                        return Err(err);
                    }

                    if let Err(err) = fs::rename(&temp_path_for_task, &final_path_for_task) {
                        let _ = fs::remove_file(&temp_path_for_task);
                        return Err(format!("Failed to finalize zip: {}", err));
                    }

                    Ok(final_path_for_task)
                })
                .await
                .map_err(|err| format!("Failed to join compression task: {}", err))??;

            Ok(CompressToZipResponse {
                path: created_path.to_string_lossy().to_string(),
            })
        }
        "smb" => {
            dest_provider.read_directory(&dest_location).await?;
            let strip_root = if source_locations.len() == 1 {
                let metadata = dest_provider
                    .get_file_metadata(&source_locations[0])
                    .await?;
                metadata.is_directory
            } else {
                false
            };
            let (entries, empty_dirs) =
                collect_remote_zip_entries(&dest_provider, source_locations.clone(), strip_root)
                    .await?;
            if entries.is_empty() && empty_dirs.is_empty() && !strip_root {
                return Err("No files to compress".to_string());
            }

            let existing = dest_provider.read_directory(&dest_location).await?;
            let existing_names: HashSet<String> = existing
                .entries
                .iter()
                .map(|item| item.name.clone())
                .collect();
            let mut final_name: Option<String> = None;
            for i in 1..1000usize {
                let candidate = numbered_name_variant(&sanitized_name, i);
                if !existing_names.contains(&candidate) {
                    final_name = Some(candidate);
                    break;
                }
            }
            let final_name =
                final_name.ok_or_else(|| "Unable to allocate a unique zip name".to_string())?;

            let authority = dest_location
                .authority()
                .ok_or_else(|| "SMB destination missing server".to_string())?;
            let (hostname, share, dest_rel) =
                crate::locations::smb::parse_smb_path(authority, dest_location.path())?;
            let dest_file_rel = if dest_rel == "/" {
                format!("/{}", final_name)
            } else {
                format!("{}/{}", dest_rel.trim_end_matches('/'), final_name)
            };

            let temp_zip_path =
                std::env::temp_dir().join(format!("marlin-zip-{}.zip", Uuid::new_v4()));

            let app_handle = app.clone();
            let entries_for_task = entries.clone();
            let empty_dirs_for_task = empty_dirs.clone();
            let temp_zip_for_task = temp_zip_path.clone();
            let archive_name_for_task = final_name.clone();
            let hostname_for_task = hostname.clone();
            let share_for_task = share.clone();
            let dest_file_rel_for_task = dest_file_rel.clone();

            tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
                let emit_progress = entries_for_task.len() >= COMPRESS_PROGRESS_ENTRY_THRESHOLD;
                let write_result = write_zip_from_smb_entries(
                    &app_handle,
                    &archive_name_for_task,
                    &temp_zip_for_task,
                    &entries_for_task,
                    &empty_dirs_for_task,
                );
                if let Err(err) = write_result {
                    if emit_progress {
                        emit_compress_progress_update(
                            &app_handle,
                            CompressProgressPayload {
                                archive_name: archive_name_for_task.clone(),
                                entry_name: None,
                                completed: 0,
                                total: entries_for_task.len(),
                                finished: true,
                                error: Some(err.clone()),
                            },
                        );
                    }
                    let _ = fs::remove_file(&temp_zip_for_task);
                    return Err(err);
                }

                use crate::locations::smb::{client, get_server_credentials};
                use marlin_smb_client::protocol::methods;

                let creds = get_server_credentials(&hostname_for_task)?;
                let params = serde_json::json!({
                    "credentials": {
                        "hostname": hostname_for_task,
                        "username": creds.username,
                        "password": creds.password,
                        "domain": creds.domain
                    },
                    "share": share_for_task,
                    "source_path": temp_zip_for_task.to_string_lossy().to_string(),
                    "dest_path": dest_file_rel_for_task
                });

                let upload_result: Result<serde_json::Value, String> =
                    client::call_method(methods::UPLOAD_FILE, params);
                if let Err(err) = upload_result {
                    let _ = fs::remove_file(&temp_zip_for_task);
                    return Err(err);
                }

                let _ = fs::remove_file(&temp_zip_for_task);
                Ok(())
            })
            .await
            .map_err(|err| format!("Failed to join compression task: {}", err))??;

            let dest_dir_raw = dest_location.raw().to_string();
            let final_path = join_dest_raw(&dest_scheme, &dest_dir_raw, &final_name);

            Ok(CompressToZipResponse { path: final_path })
        }
        "gdrive" => {
            dest_provider.read_directory(&dest_location).await?;
            let strip_root = if source_locations.len() == 1 {
                let metadata = dest_provider
                    .get_file_metadata(&source_locations[0])
                    .await?;
                metadata.is_directory
            } else {
                false
            };
            let (entries, empty_dirs) =
                collect_remote_zip_entries(&dest_provider, source_locations.clone(), strip_root)
                    .await?;
            if entries.is_empty() && empty_dirs.is_empty() && !strip_root {
                return Err("No files to compress".to_string());
            }

            let email = crate::locations::gdrive::account(&dest_location)?;
            let folder_id = get_folder_id_by_path(email, dest_location.path()).await?;

            let mut final_name: Option<String> = None;
            for i in 1..1000usize {
                let candidate = numbered_name_variant(&sanitized_name, i);
                if !name_exists_in_folder(email, &folder_id, &candidate).await? {
                    final_name = Some(candidate);
                    break;
                }
            }
            let final_name =
                final_name.ok_or_else(|| "Unable to allocate a unique zip name".to_string())?;

            let mut local_entries: Vec<LocalZipEntry> = Vec::new();
            for entry in &entries {
                let file_id = entry
                    .remote_id
                    .as_ref()
                    .ok_or_else(|| format!("Missing Google Drive file id for {}", entry.name))?;
                match download_file_to_temp(email, file_id, &entry.name).await {
                    Ok(temp_path) => {
                        local_entries.push(LocalZipEntry {
                            source_path: PathBuf::from(temp_path),
                            zip_path: entry.zip_path.clone(),
                            expected_identity: None,
                        });
                    }
                    Err(err) => {
                        for entry in &local_entries {
                            let _ = fs::remove_file(&entry.source_path);
                        }
                        return Err(err);
                    }
                }
            }

            let temp_zip_path =
                std::env::temp_dir().join(format!("marlin-zip-{}.zip", Uuid::new_v4()));

            let app_handle = app.clone();
            let entries_for_task = local_entries.clone();
            let empty_dirs_for_task = empty_dirs.clone();
            let temp_zip_for_task = temp_zip_path.clone();
            let archive_name_for_task = final_name.clone();

            tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
                let emit_progress = entries_for_task.len() >= COMPRESS_PROGRESS_ENTRY_THRESHOLD;
                let write_result = write_zip_from_local_entries(
                    &app_handle,
                    &archive_name_for_task,
                    &temp_zip_for_task,
                    &entries_for_task,
                    &empty_dirs_for_task,
                );

                for entry in &entries_for_task {
                    let _ = fs::remove_file(&entry.source_path);
                }

                if let Err(err) = write_result {
                    if emit_progress {
                        emit_compress_progress_update(
                            &app_handle,
                            CompressProgressPayload {
                                archive_name: archive_name_for_task.clone(),
                                entry_name: None,
                                completed: 0,
                                total: entries_for_task.len(),
                                finished: true,
                                error: Some(err.clone()),
                            },
                        );
                    }
                    let _ = fs::remove_file(&temp_zip_for_task);
                    return Err(err);
                }

                Ok(())
            })
            .await
            .map_err(|err| format!("Failed to join compression task: {}", err))??;

            if let Err(err) =
                upload_file_to_gdrive(email, &temp_zip_path, &folder_id, &final_name).await
            {
                let _ = fs::remove_file(&temp_zip_path);
                return Err(err);
            }
            let _ = fs::remove_file(&temp_zip_path);

            let dest_dir_raw = dest_location.raw().to_string();
            let final_path = join_dest_raw(&dest_scheme, &dest_dir_raw, &final_name);

            Ok(CompressToZipResponse { path: final_path })
        }
        _ => Err("Provider not supported for compression".to_string()),
    }
}

#[command]
pub fn get_system_accent_color() -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        // Try AppleHighlightColor first — includes a color name token we can map
        if let Ok(output) = OsCommand::new("defaults")
            .arg("read")
            .arg("-g")
            .arg("AppleHighlightColor")
            .output()
        {
            if output.status.success() {
                let s = String::from_utf8_lossy(&output.stdout);
                let tokens: Vec<&str> = s.split_whitespace().collect();
                if let Some(name) = tokens.last() {
                    let hex = match name.to_lowercase().as_str() {
                        "blue" => "#0a84ff",
                        "purple" => "#bf5af2",
                        "pink" => "#ff375f",
                        "red" => "#ff453a",
                        "orange" => "#ff9f0a",
                        "yellow" => "#ffd60a",
                        "green" => "#30d158",
                        "graphite" => "#8e8e93",
                        _ => "",
                    };
                    if !hex.is_empty() {
                        return Ok(hex.to_string());
                    }
                }

                // Fallback: parse first 3 floats as RGB 0..1
                let mut nums = tokens.iter().filter_map(|t| t.parse::<f32>().ok());
                if let (Some(r), Some(g), Some(b)) = (nums.next(), nums.next(), nums.next()) {
                    let to_byte = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
                    let (r, g, b) = (to_byte(r), to_byte(g), to_byte(b));
                    return Ok(format!("#{:02x}{:02x}{:02x}", r, g, b));
                }
            }
        }
        // Final fallback
        Ok("#3584e4".to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok("#3584e4".to_string())
    }
}

#[tauri::command]
pub fn get_application_icon(path: String, size: Option<u32>) -> Result<String, String> {
    // On macOS, prefer native AppKit icon rendering; otherwise unsupported.
    #[cfg(target_os = "macos")]
    {
        let size = size.unwrap_or(96);
        return crate::macos_icons::app_icon_png_base64(&path, size);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        let _ = size;
        Err("get_application_icon is only supported on macOS".to_string())
    }
}

#[tauri::command]
pub fn render_svg_to_png(svg: String, size: Option<u32>) -> Result<String, String> {
    let opt = resvg::usvg::Options::default();
    let resolvers = resvg::usvg::Resolvers::default();
    let tree = resvg::usvg::Tree::from_data(svg.as_bytes(), &opt, &resolvers)
        .map_err(|e| format!("SVG parse error: {:?}", e))?;

    // Allocate pixmap
    let target = size.unwrap_or(64).max(1);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(target, target)
        .ok_or_else(|| "Failed to allocate pixmap".to_string())?;

    // Fit into square with a small padding to avoid bleeding against edges
    let svg_size = tree.size();
    let (w, h) = (svg_size.width().max(1.0), svg_size.height().max(1.0));
    let padding = (target as f32 * 0.08).round();
    let inner = (target as f32 - 2.0 * padding).max(1.0);
    let s = (inner / w).min(inner / h);
    let scaled_w = w * s;
    let scaled_h = h * s;
    let mut ts = resvg::tiny_skia::Transform::from_scale(s, s);
    let tx = ((target as f32 - scaled_w) * 0.5).round();
    let ty = ((target as f32 - scaled_h) * 0.5).round();
    ts = ts.post_translate(tx, ty);

    let mut pmut = pixmap.as_mut();
    resvg::render(&tree, ts, &mut pmut);

    // Convert premultiplied RGBA to straight RGBA
    let data = pixmap.data();
    let mut rgba = Vec::with_capacity(data.len());
    for px in data.chunks_exact(4) {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let a = px[3] as u32;
        if a == 0 {
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let ur = ((r * 255 + a / 2) / a).min(255) as u8;
            let ug = ((g * 255 + a / 2) / a).min(255) as u8;
            let ub = ((b * 255 + a / 2) / a).min(255) as u8;
            rgba.extend_from_slice(&[ur, ug, ub, a as u8]);
        }
    }

    // Encode PNG with the image crate
    let img = image::ImageBuffer::<image::Rgba<u8>, _>::from_vec(target, target, rgba)
        .ok_or_else(|| "Failed to create image buffer".to_string())?;
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .map_err(|e| format!("PNG encode error: {}", e))?;

    let data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(out)
    );
    Ok(data_url)
}

#[tauri::command]
pub fn update_hidden_files_menu(
    _app: tauri::AppHandle,
    menu_state: tauri::State<crate::state::MenuState<tauri::Wry>>,
    checked: bool,
    source: Option<String>,
) -> Result<(), String> {
    let _source_str = source.unwrap_or_else(|| "UNKNOWN".to_string());

    let item_guard = menu_state
        .show_hidden_item
        .lock()
        .map_err(|e| format!("Failed to acquire lock: {}", e))?;

    if let Some(ref item) = *item_guard {
        item.set_checked(checked).map_err(|e| e.to_string())?;
    } else {
        return Err("Menu item not found in state".to_string());
    }
    // Update the stored boolean for consistency
    if let Ok(mut flag) = menu_state.show_hidden_checked.lock() {
        *flag = checked;
    }

    Ok(())
}

#[tauri::command]
pub fn update_folders_first_menu(
    _app: tauri::AppHandle,
    menu_state: tauri::State<crate::state::MenuState<tauri::Wry>>,
    checked: bool,
    _source: Option<String>,
) -> Result<(), String> {
    // Update the menu item checked state if available
    if let Ok(item_guard) = menu_state.folders_first_item.lock() {
        if let Some(ref item) = *item_guard {
            item.set_checked(checked).map_err(|e| e.to_string())?;
        }
    }

    // Update the stored boolean
    if let Ok(mut flag) = menu_state.folders_first_checked.lock() {
        *flag = checked;
    }

    Ok(())
}

#[tauri::command]
pub fn update_sort_menu_state(
    _app: tauri::AppHandle,
    menu_state: tauri::State<crate::state::MenuState<tauri::Wry>>,
    sort_by: String,
    ascending: bool,
) -> Result<(), String> {
    if let Ok(mut sb) = menu_state.current_sort_by.lock() {
        *sb = sort_by;
    }
    if let Ok(mut asc) = menu_state.sort_order_asc_checked.lock() {
        *asc = ascending;
    }
    // Update system menu checkboxes if available
    let set_checked =
        |item_mutex: &std::sync::Mutex<Option<tauri::menu::CheckMenuItem<tauri::Wry>>>,
         value: bool| {
            if let Ok(item_guard) = item_mutex.lock() {
                if let Some(ref item) = *item_guard {
                    let _ = item.set_checked(value);
                }
            }
        };
    match menu_state
        .current_sort_by
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| "name".to_string())
        .as_str()
    {
        "name" => {
            set_checked(&menu_state.sort_name_item, true);
            set_checked(&menu_state.sort_size_item, false);
            set_checked(&menu_state.sort_type_item, false);
            set_checked(&menu_state.sort_modified_item, false);
        }
        "size" => {
            set_checked(&menu_state.sort_name_item, false);
            set_checked(&menu_state.sort_size_item, true);
            set_checked(&menu_state.sort_type_item, false);
            set_checked(&menu_state.sort_modified_item, false);
        }
        "type" => {
            set_checked(&menu_state.sort_name_item, false);
            set_checked(&menu_state.sort_size_item, false);
            set_checked(&menu_state.sort_type_item, true);
            set_checked(&menu_state.sort_modified_item, false);
        }
        "modified" => {
            set_checked(&menu_state.sort_name_item, false);
            set_checked(&menu_state.sort_size_item, false);
            set_checked(&menu_state.sort_type_item, false);
            set_checked(&menu_state.sort_modified_item, true);
        }
        _ => {}
    }
    set_checked(&menu_state.sort_asc_item, ascending);
    set_checked(&menu_state.sort_desc_item, !ascending);
    Ok(())
}

#[derive(serde::Serialize)]
pub struct SystemDrive {
    pub name: String,
    pub path: String,
    pub drive_type: String,
    pub is_ejectable: bool,
}

#[command]
pub fn get_system_drives() -> Result<Vec<SystemDrive>, String> {
    let mut drives = Vec::new();

    #[cfg(target_os = "windows")]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        // Get all logical drives on Windows
        let mut drive_strings = vec![0u16; 256];
        let length = unsafe {
            windows::Win32::Storage::FileSystem::GetLogicalDriveStringsW(
                drive_strings.len() as u32,
                drive_strings.as_mut_ptr(),
            )
        };

        if length > 0 && length < drive_strings.len() as u32 {
            drive_strings.truncate(length as usize);
            let drives_str = OsString::from_wide(&drive_strings);
            let drives_string = drives_str.to_string_lossy();

            for drive in drives_string.split('\0').filter(|s| !s.is_empty()) {
                if drive.len() >= 3 {
                    drives.push(SystemDrive {
                        name: format!("Local Disk ({})", &drive[..2]),
                        path: drive.to_string(),
                        drive_type: "system".to_string(),
                        is_ejectable: false, // TODO: Check if removable drive
                    });
                }
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        // On Unix-like systems, add the root filesystem
        drives.push(SystemDrive {
            name: "File System".to_string(),
            path: "/".to_string(),
            drive_type: "system".to_string(),
            is_ejectable: false,
        });

        // On macOS, also try to add mounted volumes
        #[cfg(target_os = "macos")]
        {
            if let Ok(entries) = std::fs::read_dir("/Volumes") {
                for entry in entries.flatten() {
                    if let Ok(metadata) = entry.metadata() {
                        if metadata.is_dir() {
                            let name = entry.file_name().to_string_lossy().to_string();
                            if name != "Macintosh HD" {
                                // Skip default system volume
                                drives.push(SystemDrive {
                                    name: name.clone(),
                                    path: format!("/Volumes/{}", name),
                                    drive_type: "volume".to_string(),
                                    is_ejectable: true,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(drives)
}

#[command]
pub async fn eject_drive(path: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // On macOS, use diskutil to eject the volume
        let output = TokioCommand::new("diskutil")
            .arg("eject")
            .arg(&path)
            .output()
            .await
            .map_err(|e| format!("Failed to run diskutil: {}", e))?;

        if output.status.success() {
            Ok(())
        } else {
            let error_msg = String::from_utf8_lossy(&output.stderr);
            Err(format!("Failed to eject drive: {}", error_msg))
        }
    }

    #[cfg(target_os = "linux")]
    {
        // On Linux, use umount command
        let output = TokioCommand::new("umount")
            .arg(&path)
            .output()
            .await
            .map_err(|e| format!("Failed to run umount: {}", e))?;

        if output.status.success() {
            Ok(())
        } else {
            let error_msg = String::from_utf8_lossy(&output.stderr);
            Err(format!("Failed to eject drive: {}", error_msg))
        }
    }

    #[cfg(target_os = "windows")]
    {
        // On Windows, we would need to use Windows API for safe removal
        // For now, return an error as it requires more complex implementation
        Err("Drive ejection not yet implemented for Windows".to_string())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err("Drive ejection not supported on this platform".to_string())
    }
}

// Global thumbnail service instance
static THUMBNAIL_SERVICE: OnceCell<Result<Arc<crate::thumbnails::ThumbnailService>, String>> =
    OnceCell::const_new();

/// Get the thumbnail service instance, initializing it if necessary.
/// This is exported for use by other modules (e.g., fs_watcher for cache invalidation).
pub async fn get_thumbnail_service() -> Result<Arc<crate::thumbnails::ThumbnailService>, String> {
    THUMBNAIL_SERVICE
        .get_or_init(|| async {
            crate::thumbnails::ThumbnailService::new()
                .await
                .map(Arc::new)
        })
        .await
        .clone()
}

#[tauri::command]
pub async fn request_thumbnail(
    path: String,
    size: Option<u32>,
    quality: Option<String>,
    priority: Option<String>,
    format: Option<String>,
    accent: Option<crate::thumbnails::AccentColor>,
) -> Result<crate::thumbnails::ThumbnailResponse, String> {
    let service = get_thumbnail_service().await?;

    let quality = match quality.as_deref() {
        Some("low") => crate::thumbnails::ThumbnailQuality::Low,
        Some("high") => crate::thumbnails::ThumbnailQuality::High,
        _ => crate::thumbnails::ThumbnailQuality::Medium,
    };

    let priority = match priority.as_deref() {
        Some("high") => crate::thumbnails::ThumbnailPriority::High,
        Some("low") => crate::thumbnails::ThumbnailPriority::Low,
        _ => crate::thumbnails::ThumbnailPriority::Medium,
    };

    let format = match format.as_deref() {
        Some("jpeg") => crate::thumbnails::ThumbnailFormat::JPEG,
        Some("png") => crate::thumbnails::ThumbnailFormat::PNG,
        _ => crate::thumbnails::ThumbnailFormat::WebP,
    };

    let request = crate::thumbnails::ThumbnailRequest {
        id: crate::thumbnails::generate_request_id(),
        path: crate::locations::kept_address(&path),
        size: size.unwrap_or(128),
        quality,
        priority,
        format,
        accent,
    };

    service.request_thumbnail(request).await
}

#[tauri::command]
pub async fn initialize_thumbnail_service() -> bool {
    if let Some(existing) = THUMBNAIL_SERVICE.get() {
        return match existing {
            Ok(_) => {
                info!("Thumbnail service prewarm skipped; already running");
                true
            }
            Err(err) => {
                warn!("Thumbnail service prewarm previously failed: {err}");
                false
            }
        };
    }

    let start = Instant::now();
    match get_thumbnail_service().await {
        Ok(_) => {
            let elapsed_ms = start.elapsed().as_millis();
            info!("Thumbnail service prewarmed in {elapsed_ms}ms");
            true
        }
        Err(err) => {
            warn!("Thumbnail service prewarm failed: {err}");
            false
        }
    }
}

#[tauri::command]
pub async fn cancel_thumbnail(request_id: String) -> Result<bool, String> {
    let service = get_thumbnail_service().await?;
    Ok(service.cancel_request(&request_id).await)
}

#[tauri::command]
pub async fn cancel_all_thumbnails() -> Result<bool, String> {
    let service = get_thumbnail_service().await?;
    Ok(service.cancel_all())
}

#[tauri::command]
pub async fn get_thumbnail_cache_stats() -> Result<crate::thumbnails::cache::CacheStats, String> {
    let service = get_thumbnail_service().await?;
    Ok(service.get_cache_stats().await)
}

#[tauri::command]
pub async fn clear_thumbnail_cache() -> Result<(), String> {
    let service = get_thumbnail_service().await?;
    service.clear_cache().await
}

fn map_reveal_path_error(err: std::io::Error) -> String {
    match err.kind() {
        ErrorKind::NotFound => format_error(error_codes::ENOENT, "Item not found."),
        ErrorKind::PermissionDenied => format_error(error_codes::EPERM, "Permission denied."),
        _ => format_error(
            error_codes::EOPEN,
            &format!("Failed to resolve path: {}", err),
        ),
    }
}

/// Returns the platform-specific label for "Show in File Browser" menu item.
fn get_reveal_in_browser_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Show in Finder"
    }
    #[cfg(target_os = "windows")]
    {
        "Show in Explorer"
    }
    #[cfg(target_os = "linux")]
    {
        "Show in Files"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "Show in File Browser"
    }
}

#[command]
pub fn reveal_in_file_browser(path: String) -> Result<(), String> {
    let expanded = expand_path(&path)?;
    // Canonicalize only the parent directory to preserve symlinks.
    // fs::canonicalize would resolve symlinks to their target, but users expect
    // "Show in Finder/Explorer" to reveal the symlink itself, not the target.
    let canonical = if let Some(parent) = expanded.parent() {
        let canonical_parent = fs::canonicalize(parent).map_err(map_reveal_path_error)?;
        if let Some(file_name) = expanded.file_name() {
            canonical_parent.join(file_name)
        } else {
            canonical_parent
        }
    } else {
        // Root path or no parent - canonicalize directly
        fs::canonicalize(&expanded).map_err(map_reveal_path_error)?
    };
    // Verify the path exists (for symlinks, check the link itself, not the target)
    if !expanded.exists() && !expanded.symlink_metadata().is_ok() {
        return Err(format_error(error_codes::ENOENT, "Item not found."));
    }

    #[cfg(target_os = "macos")]
    {
        OsCommand::new("open")
            .args(["-R", canonical.to_string_lossy().as_ref()])
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                format_error(
                    error_codes::EOPEN,
                    &format!("Failed to launch Finder: {}", e),
                )
            })
    }

    #[cfg(target_os = "windows")]
    {
        let mut path_str = canonical.to_string_lossy().to_string();
        if let Some(stripped) = path_str.strip_prefix(r"\\?\UNC\") {
            path_str = format!(r"\\{}", stripped);
        } else if let Some(stripped) = path_str.strip_prefix(r"\\?\") {
            path_str = stripped.to_string();
        }
        let path_str = path_str.replace('/', "\\");
        let select_arg = format!("/select,\"{}\"", path_str);
        OsCommand::new("explorer")
            .arg(select_arg)
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                format_error(
                    error_codes::EOPEN,
                    &format!("Failed to launch Explorer: {}", e),
                )
            })
    }

    #[cfg(target_os = "linux")]
    {
        let is_dir = canonical.is_dir();
        let select_target = canonical.to_string_lossy().to_string();
        let open_target = if is_dir {
            canonical.to_string_lossy().to_string()
        } else {
            canonical
                .parent()
                .map(|parent| parent.to_string_lossy().to_string())
                .ok_or_else(|| {
                    format_error(error_codes::EOPEN, "Unable to resolve parent directory.")
                })?
        };

        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_lowercase();

        let managers: Vec<&str> = if desktop.contains("kde") {
            vec!["dolphin"]
        } else if desktop.contains("cinnamon") || desktop.contains("mate") {
            vec!["nemo"]
        } else if desktop.contains("gnome")
            || desktop.contains("unity")
            || desktop.contains("ubuntu")
        {
            vec!["nautilus"]
        } else {
            // Fallback: try common file managers in order
            vec!["nautilus", "dolphin", "nemo"]
        };

        for manager in managers {
            if OsCommand::new(manager)
                .arg("--select")
                .arg(&select_target)
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }

        OsCommand::new("xdg-open")
            .arg(&open_target)
            .spawn()
            .map(|_| ())
            .map_err(|e| {
                format_error(
                    error_codes::EOPEN,
                    &format!("Failed to launch file manager: {}", e),
                )
            })
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(format_error(
            error_codes::EOPEN,
            "Reveal in file browser is not supported on this platform.",
        ))
    }
}

#[command]
pub fn open_path(path: String) -> Result<(), String> {
    // Normalize path (~ expansion is already handled on the frontend for navigation)
    let path_str = path;

    #[cfg(target_os = "macos")]
    {
        let status = OsCommand::new("open")
            .arg(&path_str)
            .status()
            .map_err(|e| format!("Failed to spawn 'open': {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("'open' exited with status: {}", status))
        }
    }

    #[cfg(target_os = "windows")]
    {
        // Use cmd start to let the shell decide the default handler
        // start requires a window title arg (empty string)
        let status = OsCommand::new("cmd")
            .args(["/C", "start", "", &path_str])
            .status()
            .map_err(|e| format!("Failed to spawn 'start': {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("'start' exited with status: {}", status))
        }
    }

    #[cfg(target_os = "linux")]
    {
        // Try xdg-open first, then gio as a fallback
        let try_xdg = OsCommand::new("xdg-open").arg(&path_str).status();
        match try_xdg {
            Ok(status) if status.success() => Ok(()),
            _ => {
                let status = OsCommand::new("gio")
                    .args(["open", &path_str])
                    .status()
                    .map_err(|e| format!("Failed to spawn 'gio open': {}", e))?;
                if status.success() {
                    Ok(())
                } else {
                    Err(format!("'gio open' exited with status: {}", status))
                }
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err("open_path is not supported on this platform".to_string())
    }
}

#[command]
pub fn open_paths(paths: Vec<String>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        // One call hands every file to the system together, so files for the same app
        // arrive as one request (two images share one Preview window).
        let output = OsCommand::new("open")
            .args(&paths)
            .output()
            .map_err(|e| format!("Failed to spawn 'open': {}", e))?;
        if output.status.success() {
            Ok(())
        } else {
            // `open` names the file it could not open on stderr. That is the whole error the user sees.
            Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = paths;
        Err("open_paths is not supported on this platform".to_string())
    }
}

#[command]
pub fn open_path_with(path: String, application_path: String) -> Result<(), String> {
    let expanded_path = expand_path(&path)?;
    let expanded_application = expand_path(&application_path)?;

    let file_path = PathBuf::from(&expanded_path);
    if !file_path.exists() {
        return Err("Target path does not exist".to_string());
    }

    let app_path = PathBuf::from(&expanded_application);
    if !app_path.exists() {
        return Err("Selected application path does not exist".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        let status = OsCommand::new("open")
            .arg("-a")
            .arg(&expanded_application)
            .arg(&expanded_path)
            .status()
            .map_err(|e| format!("Failed to spawn 'open -a': {}", e))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("'open -a' exited with status: {}", status))
        };
    }

    #[cfg(target_os = "windows")]
    {
        return OsCommand::new(&expanded_application)
            .arg(&expanded_path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to launch application: {}", e));
    }

    #[cfg(target_os = "linux")]
    {
        return OsCommand::new(&expanded_application)
            .arg(&expanded_path)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to launch application: {}", e));
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err("open_path_with is not supported on this platform".to_string())
    }
}

#[command]
pub fn new_window(app: AppHandle, path: Option<String>) -> Result<(), String> {
    let window_label = format!(
        "window-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );

    let mut url = tauri::WebviewUrl::App("index.html".into());

    // If a path is provided, pass it as a query parameter
    if let Some(initial_path) = path {
        let encoded_path = urlencoding::encode(&initial_path);
        url = tauri::WebviewUrl::App(format!("index.html?path={}", encoded_path).into());
    }

    let builder = tauri::WebviewWindowBuilder::new(&app, &window_label, url)
        .title("")
        .inner_size(1200.0, 800.0)
        .resizable(true)
        .fullscreen(false)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(18.0, 18.0));

    let _window = builder
        .build()
        .map_err(|e| format!("Failed to create window: {}", e))?;

    Ok(())
}

#[command]
pub fn open_folder_size_window(
    app: AppHandle,
    targets: Vec<FolderSizeTargetPayload>,
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("At least one directory must be selected".to_string());
    }

    if !targets.iter().any(|target| target.is_directory) {
        return Err("Folder size requires at least one directory".to_string());
    }

    let mut unique = HashSet::new();
    let mut deduped: Vec<FolderSizeTargetPayload> = Vec::new();
    let mut path_args: Vec<String> = Vec::new();

    for target in targets {
        if unique.insert(target.path.clone()) {
            path_args.push(target.path.clone());
            deduped.push(target);
        }
    }

    if deduped.is_empty() {
        return Err("At least one directory must be selected".to_string());
    }

    let request_id = Uuid::new_v4().to_string();

    let url = tauri::WebviewUrl::App("index.html?view=folder-size".into());

    let payload = FolderSizeInitPayload {
        request_id: request_id.clone(),
        targets: deduped,
        auto_start: true,
        initial_error: None,
    };

    if let Some(existing) = app.get_webview_window(FOLDER_SIZE_WINDOW_LABEL) {
        FOLDER_SIZE_QUEUE.queue(&app, payload.clone());
        schedule_folder_size_auto_start(&app, request_id, path_args);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let builder = tauri::WebviewWindowBuilder::new(&app, FOLDER_SIZE_WINDOW_LABEL, url)
        .title("Folder Size")
        .inner_size(420.0, 480.0)
        .resizable(false)
        .fullscreen(false)
        .minimizable(false)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(18.0, 18.0));

    FOLDER_SIZE_QUEUE.set_ready(false);

    let _window = builder
        .build()
        .map_err(|e| format!("Failed to create folder size window: {}", e))?;

    FOLDER_SIZE_QUEUE.queue(&app, payload);
    schedule_folder_size_auto_start(&app, request_id, path_args);

    Ok(())
}

#[command]
pub fn folder_size_window_ready(app: AppHandle) -> Result<(), String> {
    FOLDER_SIZE_QUEUE.set_ready(true);
    FOLDER_SIZE_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn folder_size_window_unready() -> Result<(), String> {
    FOLDER_SIZE_QUEUE.set_ready(false);
    Ok(())
}

#[command]
pub fn show_archive_progress_window(
    app: AppHandle,
    file_name: String,
    destination_dir: String,
    format: Option<String>,
) -> Result<(), String> {
    let payload = ArchiveProgressPayload {
        file_name,
        destination_dir,
        format: format.unwrap_or_else(|| "archive".to_string()),
    };

    if let Some(existing) = app.get_webview_window(ARCHIVE_PROGRESS_WINDOW_LABEL) {
        ARCHIVE_PROGRESS_QUEUE.queue(&app, payload);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=archive-progress".into());
    let builder = tauri::WebviewWindowBuilder::new(&app, ARCHIVE_PROGRESS_WINDOW_LABEL, url)
        .title("Extracting Archive")
        .inner_size(420.0, 480.0)
        .resizable(false)
        .fullscreen(false)
        .minimizable(true)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    ARCHIVE_PROGRESS_QUEUE.set_ready(false);

    builder
        .build()
        .map_err(|e| format!("Failed to create archive progress window: {}", e))?;

    ARCHIVE_PROGRESS_QUEUE.queue(&app, payload);
    Ok(())
}

#[command]
pub fn hide_archive_progress_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(ARCHIVE_PROGRESS_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close archive progress window: {err}");
        }
    }

    ARCHIVE_PROGRESS_QUEUE.set_ready(false);
    ARCHIVE_PROGRESS_QUEUE.clear_pending();
    Ok(())
}

#[command]
pub fn archive_progress_window_ready(app: AppHandle) -> Result<(), String> {
    ARCHIVE_PROGRESS_QUEUE.set_ready(true);
    ARCHIVE_PROGRESS_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn archive_progress_window_unready() -> Result<(), String> {
    ARCHIVE_PROGRESS_QUEUE.set_ready(false);
    Ok(())
}

#[command]
pub fn show_compress_progress_window(
    app: AppHandle,
    archive_name: String,
    total_items: usize,
) -> Result<(), String> {
    let payload = CompressProgressPayload {
        archive_name,
        entry_name: None,
        completed: 0,
        total: total_items,
        finished: false,
        error: None,
    };

    if let Some(existing) = app.get_webview_window(COMPRESS_PROGRESS_WINDOW_LABEL) {
        COMPRESS_PROGRESS_QUEUE.queue(&app, payload);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=compress-progress".into());
    let builder = tauri::WebviewWindowBuilder::new(&app, COMPRESS_PROGRESS_WINDOW_LABEL, url)
        .title("Compressing Items")
        .inner_size(420.0, 440.0)
        .resizable(false)
        .fullscreen(false)
        .minimizable(true)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    COMPRESS_PROGRESS_QUEUE.set_ready(false);

    builder
        .build()
        .map_err(|e| format!("Failed to create compress progress window: {}", e))?;

    COMPRESS_PROGRESS_QUEUE.queue(&app, payload);
    Ok(())
}

#[command]
pub fn hide_compress_progress_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(COMPRESS_PROGRESS_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close compress progress window: {err}");
        }
    }

    COMPRESS_PROGRESS_QUEUE.set_ready(false);
    COMPRESS_PROGRESS_QUEUE.clear_pending();
    Ok(())
}

#[command]
pub fn compress_progress_window_ready(app: AppHandle) -> Result<(), String> {
    COMPRESS_PROGRESS_QUEUE.set_ready(true);
    COMPRESS_PROGRESS_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn compress_progress_window_unready() -> Result<(), String> {
    COMPRESS_PROGRESS_QUEUE.set_ready(false);
    Ok(())
}

#[command]
pub fn show_clipboard_progress_window(
    app: AppHandle,
    operation: String,
    destination: String,
    total_items: usize,
) -> Result<(), String> {
    // Don't show the progress window while the conflict dialog is open —
    // it would overlap and steal focus from the conflict resolution UI.
    if app.get_webview_window(CONFLICT_WINDOW_LABEL).is_some() {
        return Ok(());
    }

    let payload = ClipboardProgressPayload {
        operation,
        destination,
        total_items,
    };

    if let Some(existing) = app.get_webview_window(CLIPBOARD_PROGRESS_WINDOW_LABEL) {
        CLIPBOARD_PROGRESS_QUEUE.queue(&app, payload);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=clipboard-progress".into());
    let builder = tauri::WebviewWindowBuilder::new(&app, CLIPBOARD_PROGRESS_WINDOW_LABEL, url)
        .title("Progress")
        .inner_size(420.0, 420.0)
        .resizable(false)
        .fullscreen(false)
        .minimizable(true)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    CLIPBOARD_PROGRESS_QUEUE.set_ready(false);

    builder
        .build()
        .map_err(|e| format!("Failed to create clipboard progress window: {}", e))?;

    CLIPBOARD_PROGRESS_QUEUE.queue(&app, payload);
    Ok(())
}

#[command]
pub fn hide_clipboard_progress_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(CLIPBOARD_PROGRESS_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close clipboard progress window: {err}");
        }
    }

    CLIPBOARD_PROGRESS_QUEUE.set_ready(false);
    CLIPBOARD_PROGRESS_QUEUE.clear_pending();
    Ok(())
}

#[command]
pub fn clipboard_progress_window_ready(app: AppHandle) -> Result<(), String> {
    CLIPBOARD_PROGRESS_QUEUE.set_ready(true);
    CLIPBOARD_PROGRESS_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn clipboard_progress_window_unready() -> Result<(), String> {
    CLIPBOARD_PROGRESS_QUEUE.set_ready(false);
    Ok(())
}

#[command]
pub fn show_delete_progress_window(
    app: AppHandle,
    request_id: String,
    items: Vec<DeleteItemPayload>,
) -> Result<(), String> {
    let total_items = items.len();
    let payload = DeleteProgressPayload {
        request_id,
        total_items,
        items,
    };

    if let Some(existing) = app.get_webview_window(DELETE_PROGRESS_WINDOW_LABEL) {
        DELETE_PROGRESS_QUEUE.queue(&app, payload);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=delete-progress".into());
    let builder = tauri::WebviewWindowBuilder::new(&app, DELETE_PROGRESS_WINDOW_LABEL, url)
        .title("Deleting Items")
        .inner_size(420.0, 420.0)
        .resizable(false)
        .fullscreen(false)
        .minimizable(true)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    DELETE_PROGRESS_QUEUE.set_ready(false);

    builder
        .build()
        .map_err(|e| format!("Failed to create delete progress window: {}", e))?;

    DELETE_PROGRESS_QUEUE.queue(&app, payload);
    Ok(())
}

fn configure_modal_utility_window<'a>(
    app: &'a AppHandle,
    builder: tauri::WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> tauri::WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let builder = builder
        .resizable(false)
        .fullscreen(false)
        .minimizable(false)
        .maximizable(false)
        .closable(true)
        .decorations(true);

    // Give child windows a native Edit menu so Cmd+C/X/V work in text inputs
    // instead of being intercepted by the main window's custom accelerators.
    match crate::menu::create_child_window_menu(app) {
        Ok(menu) => builder.menu(menu),
        Err(_) => builder,
    }
}

/// Opens the SMB connect window and waits for the user. `Some(address)` when they connected,
/// `None` when the window closed without a connection or another request took it.
#[command]
pub async fn open_smb_connect_window(
    app: AppHandle,
    initial_hostname: Option<String>,
) -> Result<Option<String>, String> {
    let build = || {
        let url = tauri::WebviewUrl::App("index.html?view=smb-connect".into());
        let builder = configure_modal_utility_window(
            &app,
            tauri::WebviewWindowBuilder::new(&app, SMB_CONNECT_WINDOW_LABEL, url),
        )
        .title("Add Network Share")
        .inner_size(460.0, 520.0);

        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

        builder
            .build()
            .map_err(|e| format!("Failed to create SMB connect window: {}", e))
    };
    SMB_CONNECT_REQUEST
        .ask(
            &app,
            &SMB_CONNECT_QUEUE,
            build,
            |request_id| SmbConnectInitPayload {
                initial_hostname,
                request_id,
            },
        )
        .await
}

#[command]
pub fn hide_smb_connect_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SMB_CONNECT_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close SMB connect window: {err}");
        }
    }

    SMB_CONNECT_QUEUE.set_ready(false);
    SMB_CONNECT_QUEUE.clear_pending();
    Ok(())
}

/// Bring the SMB connect window to the front, for a read that waits on its request.
#[command]
pub fn show_smb_connect_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SMB_CONNECT_WINDOW_LABEL) {
        let _ = window.show();
        let _ = window.set_focus();
    }
    Ok(())
}

#[command]
pub fn smb_connect_window_ready(app: AppHandle) -> Result<(), String> {
    SMB_CONNECT_QUEUE.set_ready(true);
    SMB_CONNECT_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn smb_connect_window_connected(request_id: u64, address: String) -> Result<(), String> {
    SMB_CONNECT_REQUEST.connect(request_id, address);
    Ok(())
}

#[command]
pub fn smb_connect_window_unready() -> Result<(), String> {
    SMB_CONNECT_QUEUE.set_ready(false);
    Ok(())
}

#[command]
pub fn open_permissions_window(app: AppHandle) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(PERMISSIONS_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=permissions".into());
    let builder = configure_modal_utility_window(
        &app,
        tauri::WebviewWindowBuilder::new(&app, PERMISSIONS_WINDOW_LABEL, url),
    )
    .title("Full Disk Access")
    .inner_size(520.0, 560.0);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    builder
        .build()
        .map_err(|e| format!("Failed to create permissions window: {}", e))?;

    Ok(())
}

#[command]
pub fn open_preferences_window(app: AppHandle) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(PREFERENCES_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=preferences".into());
    let builder = configure_modal_utility_window(
        &app,
        tauri::WebviewWindowBuilder::new(&app, PREFERENCES_WINDOW_LABEL, url),
    )
    .title("Preferences")
    .inner_size(520.0, 560.0);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

    builder
        .build()
        .map_err(|e| format!("Failed to create preferences window: {}", e))?;

    Ok(())
}

#[command]
pub fn hide_delete_progress_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(DELETE_PROGRESS_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close delete progress window: {err}");
        }
    }

    DELETE_PROGRESS_QUEUE.set_ready(false);
    DELETE_PROGRESS_QUEUE.clear_pending();
    Ok(())
}

#[command]
pub fn delete_progress_window_ready(app: AppHandle) -> Result<(), String> {
    DELETE_PROGRESS_QUEUE.set_ready(true);
    DELETE_PROGRESS_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn delete_progress_window_unready() -> Result<(), String> {
    DELETE_PROGRESS_QUEUE.set_ready(false);
    Ok(())
}

#[tauri::command]
pub fn show_native_context_menu(
    app: AppHandle,
    window_label: Option<String>,
    x: f64,
    y: f64,
    sort_by: Option<String>,
    sort_order: Option<String>,
    path: Option<String>,
    can_paste_files: Option<bool>,
    can_paste_image: Option<bool>,
    can_paste_internal: Option<bool>,
    has_file_context: Option<bool>,
    file_paths: Option<Vec<String>>,
    compress_suggested_name: Option<String>,
    extract_suggested_name: Option<String>,
    selected_is_symlink: Option<bool>,
    selection_has_directory: Option<bool>,
    selection_has_archive: Option<bool>,
    selection_is_single_archive: Option<bool>,
) -> Result<(), String> {
    // Resolve window
    let webview = if let Some(label) = window_label {
        app.get_webview_window(&label)
            .ok_or_else(|| "Window not found".to_string())?
    } else {
        app.get_webview_window("main")
            .ok_or_else(|| "Main window not found".to_string())?
    };

    // Build a native menu mirroring our React context menu
    use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder, SubmenuBuilder};

    let state: tauri::State<crate::state::MenuState<tauri::Wry>> = app.state();
    let show_hidden_checked = state
        .show_hidden_checked
        .lock()
        .map_err(|e| e.to_string())
        .map(|v| *v)
        .unwrap_or(false);
    let folders_first_checked = state
        .folders_first_checked
        .lock()
        .map_err(|e| e.to_string())
        .map(|v| *v)
        .unwrap_or(true);

    let show_hidden_item = CheckMenuItemBuilder::with_id("ctx:toggle_hidden", "Show Hidden Files")
        .checked(show_hidden_checked)
        .build(&app)
        .map_err(|e| e.to_string())?;

    // Determine effective sort_by from args or stored prefs
    let sort_by_val = if let Some(sb) = sort_by.clone() {
        sb
    } else if let Some(p) = path.clone() {
        // Try to read per-directory or global preferences for fallback
        let norm = normalize_path(p);
        if let Ok(v) = read_prefs_value() {
            if let Some(dir_prefs) = v.get("directoryPreferences").and_then(|d| d.get(&norm)) {
                if let Some(sb) = dir_prefs.get("sortBy").and_then(|x| x.as_str()) {
                    sb.to_string()
                } else {
                    v.get("globalPreferences")
                        .and_then(|g| g.get("sortBy"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("name")
                        .to_string()
                }
            } else {
                v.get("globalPreferences")
                    .and_then(|g| g.get("sortBy"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("name")
                    .to_string()
            }
        } else {
            "name".to_string()
        }
    } else {
        "name".to_string()
    };
    let sort_name = CheckMenuItemBuilder::with_id("ctx:sort_name", "Name")
        .checked(matches!(sort_by_val.as_str(), "name"))
        .build(&app)
        .map_err(|e| e.to_string())?;
    let sort_size = CheckMenuItemBuilder::with_id("ctx:sort_size", "Size")
        .checked(matches!(sort_by_val.as_str(), "size"))
        .build(&app)
        .map_err(|e| e.to_string())?;
    let sort_type = CheckMenuItemBuilder::with_id("ctx:sort_type", "Type")
        .checked(matches!(sort_by_val.as_str(), "type"))
        .build(&app)
        .map_err(|e| e.to_string())?;
    let sort_modified = CheckMenuItemBuilder::with_id("ctx:sort_modified", "Date Modified")
        .checked(matches!(sort_by_val.as_str(), "modified"))
        .build(&app)
        .map_err(|e| e.to_string())?;

    // Determine current sort order from arg or fallback to stored state
    let sort_order_asc_checked = if let Some(ord) = sort_order.as_deref() {
        ord.eq_ignore_ascii_case("asc")
    } else if let Some(p) = path.clone() {
        if let Ok(v) = read_prefs_value() {
            let norm = normalize_path(p);
            let so = v
                .get("directoryPreferences")
                .and_then(|d| d.get(&norm))
                .and_then(|dp| dp.get("sortOrder"))
                .and_then(|x| x.as_str())
                .or_else(|| {
                    v.get("globalPreferences")
                        .and_then(|g| g.get("sortOrder"))
                        .and_then(|x| x.as_str())
                });
            match so {
                Some("asc") => true,
                Some("desc") => false,
                _ => matches!(sort_by_val.as_str(), "name" | "type"),
            }
        } else {
            matches!(sort_by_val.as_str(), "name" | "type")
        }
    } else {
        state
            .sort_order_asc_checked
            .lock()
            .map_err(|e| e.to_string())
            .map(|v| *v)
            .unwrap_or(true)
    };
    // Keep backend state roughly in sync if parameter provided
    if sort_order.is_some() {
        if let Ok(mut asc) = state.sort_order_asc_checked.lock() {
            *asc = sort_order_asc_checked;
        }
    }

    let sort_order_asc = CheckMenuItemBuilder::with_id("ctx:sort_order_asc", "Ascending")
        .checked(sort_order_asc_checked)
        .build(&app)
        .map_err(|e| e.to_string())?;
    let sort_order_desc = CheckMenuItemBuilder::with_id("ctx:sort_order_desc", "Descending")
        .checked(!sort_order_asc_checked)
        .build(&app)
        .map_err(|e| e.to_string())?;

    let folders_first_item = CheckMenuItemBuilder::with_id("ctx:folders_first", "Folders on Top")
        .checked(folders_first_checked)
        .build(&app)
        .map_err(|e| e.to_string())?;

    let sort_submenu = SubmenuBuilder::new(&app, "Sort by")
        .item(&sort_name)
        .item(&sort_size)
        .item(&sort_type)
        .item(&sort_modified)
        .separator()
        .item(&sort_order_asc)
        .item(&sort_order_desc)
        .separator()
        .item(&folders_first_item)
        .build()
        .map_err(|e| e.to_string())?;

    // Only include file-specific actions when the right-click is on a file
    // (or explicit file paths are provided by the frontend).
    let selection_len = file_paths.as_ref().map(|v| v.len()).unwrap_or(0);
    let is_file_ctx = has_file_context.unwrap_or(false) || selection_len > 0;
    let has_directory_selection = selection_has_directory.unwrap_or(false);
    let has_archive_selection = selection_has_archive.unwrap_or(false);
    let single_archive_selection = selection_is_single_archive.unwrap_or(false);
    let paste_enabled = can_paste_files.unwrap_or(false)
        || can_paste_image.unwrap_or(false)
        || can_paste_internal.unwrap_or(false);

    let mut builder = MenuBuilder::new(&app);
    if is_file_ctx {
        let open_item = MenuItemBuilder::with_id("ctx:open_selected", "Open")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let rename_item = MenuItemBuilder::with_id("ctx:rename", "Rename")
            .build(&app)
            .map_err(|e| e.to_string())?;
        // Deleting, Show in Finder/Explorer, and Get Info need a local path (not archive://,
        // smb://, etc.). A selection is one folder's items, so the first path speaks for all.
        let first_path_is_local = file_paths
            .as_ref()
            .and_then(|paths| paths.first())
            .map(|p| !p.contains("://"))
            .unwrap_or(false);
        let trash_item = MenuItemBuilder::with_id("ctx:trash_selected", "Move to Trash")
            .enabled(first_path_is_local)
            .build(&app)
            .map_err(|e| e.to_string())?;
        let delete_permanently_item = MenuItemBuilder::with_id(
            "ctx:delete_selected_permanently",
            crate::menu::delete_permanently_label(),
        )
        .enabled(first_path_is_local)
        .build(&app)
        .map_err(|e| e.to_string())?;

        let copy_files_item = MenuItemBuilder::with_id("ctx:copy_files", "Copy")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let cut_files_item = MenuItemBuilder::with_id("ctx:cut_files", "Cut")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let paste_files_item = MenuItemBuilder::with_id("ctx:paste_files", "Paste")
            .enabled(paste_enabled)
            .build(&app)
            .map_err(|e| e.to_string())?;
        let compress_label = compress_suggested_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|name| format!("Compress to \"{}\"", name))
            .unwrap_or_else(|| "Compress to ZIP".to_string());
        let compress_item = MenuItemBuilder::with_id("ctx:compress_to_zip", compress_label)
            .enabled(selection_len > 0)
            .build(&app)
            .map_err(|e| e.to_string())?;
        let extract_label = extract_suggested_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|name| format!("Extract to \"{}\"", name))
            .unwrap_or_else(|| "Extract to Folder".to_string());
        let extract_folder_item = if has_archive_selection && single_archive_selection {
            Some(
                MenuItemBuilder::with_id("ctx:extract_to_folder", extract_label)
                    .build(&app)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        let copy_name_item = MenuItemBuilder::with_id("ctx:copy_name", "Copy File Name")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let copy_full_name_item = MenuItemBuilder::with_id("ctx:copy_full_name", "Copy Full Path")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let reveal_in_browser_item = if first_path_is_local {
            Some(
                MenuItemBuilder::with_id(
                    "ctx:reveal_in_file_browser",
                    get_reveal_in_browser_label(),
                )
                .build(&app)
                .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let calculate_size_item = if has_directory_selection {
            Some(
                MenuItemBuilder::with_id("ctx:calculate_total_size", "Calculate Total Size")
                    .build(&app)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        let reveal_item = if selected_is_symlink.unwrap_or(false) {
            Some(
                MenuItemBuilder::with_id("ctx:reveal_symlink", "Reveal Original Location")
                    .build(&app)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        let get_info_item = if first_path_is_local {
            Some(
                MenuItemBuilder::with_id("ctx:get_info", get_file_properties_label())
                    .build(&app)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };
        builder = builder
            .item(&open_item)
            .item(&rename_item)
            .item(&trash_item)
            .item(&delete_permanently_item)
            .separator();
        builder = builder
            .item(&copy_files_item)
            .item(&cut_files_item)
            .item(&paste_files_item)
            .item(&compress_item);
        if let Some(ref item) = extract_folder_item {
            builder = builder.item(item);
        }
        builder = builder
            .separator()
            .item(&copy_name_item)
            .item(&copy_full_name_item);
        if let Some(ref item) = reveal_in_browser_item {
            builder = builder.item(item);
        }
        if let Some(ref item) = calculate_size_item {
            builder = builder.item(item);
        }
        if let Some(ref item) = reveal_item {
            builder = builder.item(item);
        }
        if let Some(ref item) = get_info_item {
            builder = builder.item(item);
        }
        builder = builder.separator();
    } else {
        // Background context menu: paste into the current directory.
        let new_file_item = MenuItemBuilder::with_id("menu:new_file", "New File")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let new_folder_item = MenuItemBuilder::with_id("menu:new_folder", "New Folder")
            .build(&app)
            .map_err(|e| e.to_string())?;
        let paste_files_item = MenuItemBuilder::with_id("ctx:paste_files", "Paste")
            .enabled(paste_enabled)
            .build(&app)
            .map_err(|e| e.to_string())?;
        builder = builder
            .item(&new_file_item)
            .item(&new_folder_item)
            .item(&paste_files_item)
            .separator();
    }

    let ctx_menu = builder
        .items(&[&show_hidden_item, &sort_submenu])
        .build()
        .map_err(|e| e.to_string())?;

    // Popup at screen coordinates
    // Prefer using physical coordinates to avoid scaling issues.
    use tauri::{LogicalPosition, Position};

    // Some platforms may not support popup positioning; try without position if needed.
    webview
        .popup_menu_at(&ctx_menu, Position::Logical(LogicalPosition { x, y }))
        .map_err(|e| e.to_string())
}

#[command]
pub async fn calculate_folder_size(
    app: AppHandle,
    state: tauri::State<'_, FolderSizeState>,
    request_id: String,
    paths: Vec<String>,
) -> Result<(), String> {
    let trimmed_id = request_id.trim();
    if trimmed_id.is_empty() {
        return Err("request_id cannot be empty".to_string());
    }
    if paths.is_empty() {
        return Err("At least one path must be provided".to_string());
    }

    let mut unique = HashSet::new();
    let mut resolved: Vec<PathBuf> = Vec::new();
    for raw in paths {
        let expanded = expand_path(&raw)?;
        let candidate = PathBuf::from(&expanded);
        if !candidate.exists() {
            continue;
        }
        if unique.insert(candidate.clone()) {
            resolved.push(candidate);
        }
    }

    if resolved.is_empty() {
        return Err("None of the provided paths could be accessed".to_string());
    }

    let normalized_id = trimmed_id.to_string();
    let cancel_flag = Arc::new(AtomicBool::new(false));

    {
        let mut guard = state
            .tasks
            .lock()
            .map_err(|_| "Failed to access folder size state".to_string())?;
        if let Some(existing) = guard.insert(
            normalized_id.clone(),
            FolderSizeTaskHandle {
                cancel_flag: cancel_flag.clone(),
            },
        ) {
            existing.cancel_flag.store(true, Ordering::SeqCst);
        }
    }

    let app_for_task = app.clone();
    let request_key = normalized_id.clone();
    info!(
        "Starting folder size calculation task for request {}",
        request_key
    );
    tauri::async_runtime::spawn(async move {
        let paths_for_task = resolved;
        let cancel_for_task = cancel_flag;
        let app_for_compute = app_for_task.clone();
        let request_for_compute = request_key.clone();

        info!("Spawning blocking task for {} paths", paths_for_task.len());
        let join_result = tauri::async_runtime::spawn_blocking(move || {
            info!(
                "Starting walk_paths_for_size for request {}",
                request_for_compute
            );
            walk_paths_for_size(
                &app_for_compute,
                &request_for_compute,
                &paths_for_task,
                &cancel_for_task,
            )
        })
        .await;

        if let Err(join_err) = join_result {
            emit_folder_size_event(
                &app_for_task,
                &request_key,
                0,
                0,
                0,
                None,
                true,
                false,
                Some(format!("Folder size task failed: {join_err}")),
            );
        }

        {
            let folder_state = app_for_task.state::<FolderSizeState>();
            if let Ok(mut guard) = folder_state.tasks.lock() {
                guard.remove(&request_key);
            };
        }
    });

    Ok(())
}

#[command]
pub fn cancel_folder_size_calculation(
    _app: AppHandle,
    state: tauri::State<'_, FolderSizeState>,
    request_id: String,
) -> Result<(), String> {
    let trimmed_id = request_id.trim();
    if trimmed_id.is_empty() {
        return Err("request_id cannot be empty".to_string());
    }

    let handle = {
        let guard = state
            .tasks
            .lock()
            .map_err(|_| "Failed to access folder size state".to_string())?;
        guard.get(trimmed_id).cloned()
    };

    if let Some(task) = handle {
        task.cancel_flag.store(true, Ordering::SeqCst);
    }

    Ok(())
}

fn preferences_path() -> Result<PathBuf, String> {
    let base =
        dirs::config_dir().ok_or_else(|| "Could not resolve config directory".to_string())?;
    let app_dir = base.join("Marlin");
    if !app_dir.exists() {
        fs::create_dir_all(&app_dir).map_err(|e| format!("Failed to create config dir: {}", e))?;
    }
    Ok(app_dir.join("preferences.json"))
}

#[tauri::command]
pub fn read_preferences() -> Result<String, String> {
    Ok(read_prefs_value()?.to_string())
}

fn normalize_path(s: String) -> String {
    if s.is_empty() {
        return "/".to_string();
    }

    // An address takes the form `kept_address` gives, so a folder has one key however its address was written.
    if s.contains("://") {
        return crate::locations::kept_address(&s);
    }

    // A local path: no doubled or trailing slash, and a drive root keeps its slash.
    let mut result = with_slashes(&s);
    // A share path (`//server/share`) keeps its two leading slashes, as the frontend's key does.
    let share = result.starts_with("//");
    while result.contains("//") {
        result = result.replace("//", "/");
    }
    if share {
        result.insert(0, '/');
    }
    if result.len() > 1 && result.ends_with('/') {
        result.pop();
    }
    if result.len() == 2 && result.chars().nth(1) == Some(':') {
        result.push('/');
    }
    if result.is_empty() {
        result = "/".into();
    }
    result
}

fn read_prefs_value() -> Result<Value, String> {
    let path = preferences_path()?;
    if !path.exists() {
        return Ok(json!({}));
    }
    let mut file =
        fs::File::open(&path).map_err(|e| format!("Failed to open preferences: {}", e))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|e| format!("Failed to read preferences: {}", e))?;
    let mut v: Value = serde_json::from_str(&contents).unwrap_or_else(|_| json!({}));
    // Saved addresses are read in the form `normalize_path` gives, and the next write saves them so. A key in another form, such as an SFTP address with `:22`, is folded into the key for the same folder. Where both set a field, the folded key wins: a file that holds an SFTP key with `:22` holds the user's choices for that folder under it.
    if let Some(dirs) = v
        .get_mut("directoryPreferences")
        .and_then(Value::as_object_mut)
    {
        let other_forms: Vec<String> = dirs
            .keys()
            .filter(|key| normalize_path(key.to_string()) != key.as_str())
            .cloned()
            .collect();
        for key in other_forms {
            let Some(Value::Object(saved)) = dirs.remove(&key) else {
                continue;
            };
            let entry = dirs.entry(normalize_path(key)).or_insert_with(|| json!({}));
            if let Some(fields) = entry.as_object_mut() {
                fields.extend(saved);
            }
        }
    }
    if let Some(last_dir) = v.get("lastDir").and_then(Value::as_str).map(str::to_string) {
        v["lastDir"] = Value::String(normalize_path(last_dir));
    }
    Ok(v)
}

/// Held by each command that changes `preferences.json`, from its read of the file to its write. Some of these commands are async and run on several threads at once, so without it one could write back a file it read before another's change.
static PREFS_WRITE: Mutex<()> = Mutex::new(());

fn write_prefs_value(v: &Value) -> Result<(), String> {
    let path = preferences_path()?;
    let s = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    replace_file(&path, &s).map_err(|e| format!("Failed to write preferences: {}", e))
}

/// Replaces the saved file at `path` with `contents`. A reader sees the old file or the new one, never half of one, and a failed write leaves the old one whole: rename replaces it only once the new one is written. The caller holds the file's lock, so one save at a time uses the temporary name.
fn replace_file(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;

    // A file kept elsewhere through a link stays there: the rename replaces the file the link names.
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp_path = path.with_extension("json.tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // The file names the user's folders and accounts, and a rename gives the new file's mode to it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&tmp_path)
        .and_then(|mut file| file.write_all(contents.as_bytes()))?;
    fs::rename(&tmp_path, &path)
}

/// The key a folder's view settings are saved under, and the keys of its other addresses: a folder in a Google Drive mount has more than one.
async fn dir_prefs_keys(path: String) -> (String, Vec<String>) {
    let stored = crate::mount_address::stored_address(&path).await;
    (
        normalize_path(stored.address),
        stored.also.into_iter().map(normalize_path).collect(),
    )
}

/// A folder's saved view settings: the fields under `key`, with those under the `also` keys over them. Every save moves the fields under the `also` keys into `key`'s entry, so any found there were saved later: through another `gdrive://` address of the folder, or while the helper could not identify it.
fn saved_dir_prefs(v: &Value, key: &str, also: &[String]) -> Value {
    let dirs = v.get("directoryPreferences").and_then(Value::as_object);
    let mut merged = serde_json::Map::new();
    for entry in std::iter::once(key).chain(also.iter().map(String::as_str)) {
        if let Some(Value::Object(fields)) = dirs.and_then(|dirs| dirs.get(entry)) {
            merged.extend(fields.clone());
        }
    }
    Value::Object(merged)
}

/// Saves `incoming` over a folder's view settings under `key`, and moves the fields under the `also` keys into that entry first, so one folder keeps one entry.
fn save_dir_prefs(v: &mut Value, key: String, also: &[String], incoming: Value) {
    let mut existing = saved_dir_prefs(v, &key, also);
    if let (Some(obj_in), Some(obj_existing)) = (incoming.as_object(), existing.as_object_mut()) {
        for (k, val) in obj_in.iter() {
            obj_existing.insert(k.clone(), val.clone());
        }
    } else {
        existing = incoming;
    }
    if !v.get("directoryPreferences").is_some_and(Value::is_object) {
        v["directoryPreferences"] = json!({});
    }
    let dirs = v
        .get_mut("directoryPreferences")
        .and_then(Value::as_object_mut)
        .unwrap();
    for other in also {
        dirs.remove(other);
    }
    dirs.insert(key, existing);
}

#[tauri::command]
pub async fn get_dir_prefs(path: String) -> Result<String, String> {
    let (key, also) = dir_prefs_keys(path).await;
    let v = read_prefs_value()?;
    Ok(saved_dir_prefs(&v, &key, &also).to_string())
}

#[tauri::command]
pub async fn set_dir_prefs(path: String, prefs: String) -> Result<(), String> {
    let (key, also) = dir_prefs_keys(path).await;
    let incoming: Value =
        serde_json::from_str(&prefs).map_err(|e| format!("Invalid prefs JSON: {}", e))?;
    let _write = PREFS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut v = read_prefs_value()?;
    save_dir_prefs(&mut v, key, &also, incoming);
    write_prefs_value(&v)
}

#[tauri::command]
pub fn set_global_prefs(prefs: String) -> Result<(), String> {
    let _write = PREFS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut v = read_prefs_value()?;
    let incoming: Value =
        serde_json::from_str(&prefs).map_err(|e| format!("Invalid prefs JSON: {}", e))?;
    let mut merged = v.get("globalPreferences").cloned().unwrap_or(json!({}));
    if let (Some(obj_in), Some(obj_existing)) = (incoming.as_object(), merged.as_object_mut()) {
        for (k, val) in obj_in.iter() {
            obj_existing.insert(k.clone(), val.clone());
        }
    } else {
        merged = incoming;
    }
    v["globalPreferences"] = merged;
    write_prefs_value(&v)
}

#[tauri::command]
pub fn clear_all_dir_prefs() -> Result<(), String> {
    let _write = PREFS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut v = read_prefs_value()?;
    v["directoryPreferences"] = json!({});
    write_prefs_value(&v)
}

#[tauri::command]
pub async fn set_last_dir(path: String) -> Result<(), String> {
    let address = crate::mount_address::stored_address(&path).await.address;
    let _write = PREFS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut v = read_prefs_value()?;
    v["lastDir"] = Value::String(normalize_path(address));
    write_prefs_value(&v)
}

#[tauri::command]
pub fn toggle_menu_visibility(app: AppHandle) -> Result<bool, String> {
    #[cfg(target_os = "linux")]
    {
        let window = app
            .get_webview_window("main")
            .ok_or_else(|| "Main window not found".to_string())?;
        let is_visible = window.is_menu_visible().map_err(|e| e.to_string())?;
        if is_visible {
            window.hide_menu().map_err(|e| e.to_string())?;
        } else {
            window.show_menu().map_err(|e| e.to_string())?;
        }
        Ok(!is_visible)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn start_native_drag(
    paths: Vec<String>,
    preview_image: Option<String>,
    drag_offset_y: Option<f64>,
) -> Result<(), String> {
    crate::native_drag::start_native_drag(paths, preview_image, drag_offset_y)
}

#[cfg(not(target_os = "macos"))]
#[tauri::command]
pub fn start_native_drag(
    _paths: Vec<String>,
    _preview_image: Option<String>,
    _drag_offset_y: Option<f64>,
) -> Result<(), String> {
    Err("Native drag is only supported on macOS".to_string())
}

// File system watcher commands
#[command]
pub fn start_watching_directory(path: String) -> Result<(), String> {
    if let Some(watcher) = fs_watcher::get_watcher() {
        watcher.start_watching(&path)
    } else {
        Err("File system watcher not initialized".to_string())
    }
}

#[command]
pub fn stop_watching_directory(path: String) -> Result<(), String> {
    if let Some(watcher) = fs_watcher::get_watcher() {
        watcher.stop_watching(&path)
    } else {
        Err("File system watcher not initialized".to_string())
    }
}

#[command]
pub fn stop_all_watchers() -> Result<(), String> {
    if let Some(watcher) = fs_watcher::get_watcher() {
        watcher.stop_all_watchers();
        Ok(())
    } else {
        Err("File system watcher not initialized".to_string())
    }
}

#[command]
pub fn is_watching_directory(path: String) -> Result<bool, String> {
    if let Some(watcher) = fs_watcher::get_watcher() {
        Ok(watcher.is_watching(&path))
    } else {
        Ok(false)
    }
}

#[command]
pub fn get_watched_directories() -> Result<Vec<String>, String> {
    if let Some(watcher) = fs_watcher::get_watcher() {
        Ok(watcher.get_watched_paths())
    } else {
        Ok(vec![])
    }
}

/// Internal representation stored in JSON (minimal fields for persistence)
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
struct StoredPinnedDirectory {
    pub name: String,
    pub path: String,
    pub pinned_at: DateTime<Utc>,
}

/// Public representation with computed metadata (returned to frontend)
#[derive(Serialize, Clone)]
pub struct PinnedDirectory {
    pub name: String,
    pub path: String,
    pub pinned_at: DateTime<Utc>,
    pub is_git_repo: bool,
    pub is_symlink: bool,
}

/// Held by each command that changes `pinned_directories.json`, from its read of the file to its write, as `PREFS_WRITE` is for the preferences.
static PINS_WRITE: Mutex<()> = Mutex::new(());

fn pinned_directories_path() -> Result<PathBuf, String> {
    let base =
        dirs::config_dir().ok_or_else(|| "Could not resolve config directory".to_string())?;
    let app_dir = base.join("Marlin");
    if !app_dir.exists() {
        fs::create_dir_all(&app_dir).map_err(|e| format!("Failed to create config dir: {}", e))?;
    }
    Ok(app_dir.join("pinned_directories.json"))
}

/// The saved pins in the form `kept_pins` gives. A file that holds another form is saved in this one. A failed save is logged and the pins are still returned, so the sidebar never shows a password.
fn load_stored_pinned_directories() -> Result<Vec<StoredPinnedDirectory>, String> {
    let path = pinned_directories_path()?;
    if !path.exists() {
        return Ok(vec![]);
    }

    let mut file =
        fs::File::open(&path).map_err(|e| format!("Failed to open pinned directories: {}", e))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|e| format!("Failed to read pinned directories: {}", e))?;

    let parsed: Vec<StoredPinnedDirectory> = serde_json::from_str(&contents)
        .map_err(|e| format!("Failed to parse pinned directories: {}", e))?;

    let pinned_dirs = kept_pins(&parsed);
    if pinned_dirs != parsed {
        if let Err(e) = save_pinned_directories(&pinned_dirs) {
            warn!("Failed to save the cleaned pinned directories: {e}");
        }
    }

    Ok(pinned_dirs)
}

/// The pins as Marlin keeps them, in file order. Each address goes through `kept_address` and loses a trailing `/`, as `add_pinned_directory` stores one, so it holds no password and no SFTP port 22. An SFTP or SMB server root's name goes through `kept_authority`. A pin whose address equals an earlier pin's is dropped.
fn kept_pins(pins: &[StoredPinnedDirectory]) -> Vec<StoredPinnedDirectory> {
    let mut kept: Vec<StoredPinnedDirectory> = Vec::new();
    for pin in pins {
        let path = normalize_trailing_slash(&crate::locations::kept_address(&pin.path));
        if kept.iter().any(|earlier| earlier.path == path) {
            continue;
        }
        // SFTP and SMB name a server root after its authority.
        let (scheme, rest) = path.split_once("://").unwrap_or_default();
        let server_root = (scheme.eq_ignore_ascii_case("sftp")
            || scheme.eq_ignore_ascii_case("smb"))
            && !rest.contains('/');
        let name = if server_root {
            crate::locations::kept_authority(scheme, &pin.name)
        } else {
            pin.name.clone()
        };
        kept.push(StoredPinnedDirectory {
            name,
            path,
            pinned_at: pin.pinned_at,
        });
    }
    kept
}

/// Compute git repo and symlink status for a path
fn compute_pin_metadata(path: &Path) -> (bool, bool) {
    // Check if symlink using symlink_metadata (doesn't follow symlinks)
    let is_symlink = fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);

    // Check if git repo (has .git dir or file). On a network or FUSE filesystem each check is a call to the remote (#677).
    let is_git_repo = fs_utils::is_on_local_fs(path) && {
        let git_path = path.join(".git");
        git_path.is_dir() || git_path.is_file()
    };

    (is_git_repo, is_symlink)
}

#[command]
pub fn get_pinned_directories() -> Result<Vec<PinnedDirectory>, String> {
    // Loading can save the cleaned pins.
    let stored = {
        let _write = PINS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        load_stored_pinned_directories()?
    };

    // Enrich with computed metadata
    let enriched: Vec<PinnedDirectory> = stored
        .into_iter()
        .map(|stored_pin| {
            let path = Path::new(&stored_pin.path);
            let (is_git_repo, is_symlink) = compute_pin_metadata(path);

            PinnedDirectory {
                name: stored_pin.name,
                path: stored_pin.path,
                pinned_at: stored_pin.pinned_at,
                is_git_repo,
                is_symlink,
            }
        })
        .collect();

    Ok(enriched)
}

#[command]
pub async fn add_pinned_directory(
    app: AppHandle,
    path: String,
    name: Option<String>,
) -> Result<PinnedDirectory, String> {
    if path.trim().is_empty() {
        return Err("Path is required".to_string());
    }

    let input = LocationInput::Raw(path);
    let parsed = input
        .clone()
        .into_location()
        .map_err(|e| format!("Invalid path: {e}"))?;

    let (stored_path, resolved_name_opt) = if parsed.scheme() == "file" {
        let expanded = expand_path(&parsed.to_path_string())?;
        if !expanded.exists() {
            return Err("Path does not exist".to_string());
        }
        if !expanded.is_dir() {
            return Err("Path is not a directory".to_string());
        }
        let expanded_str = expanded.to_string_lossy().to_string();
        let filename = expanded
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string());
        (expanded_str, filename)
    } else {
        let (provider, location) = resolve_location(input)?;
        let metadata = provider.get_file_metadata(&location).await?;
        if !metadata.is_directory {
            return Err("Path is not a directory".to_string());
        }
        (location.raw().to_string(), Some(metadata.name))
    };

    // A folder in a mount, or an archive whose source is in one, is pinned by its address, so the pin still opens after the mount folder moves.
    let stored = crate::mount_address::stored_address(&stored_path).await;
    // A Google Drive folder may already be pinned under any of its addresses. The first is the one to store.
    let addresses: Vec<String> = std::iter::once(stored.address)
        .chain(stored.also)
        .map(|address| normalize_trailing_slash(&address))
        .collect();
    let stored_path = addresses[0].clone();

    let _write = PINS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut stored_pins = load_stored_pinned_directories()?;

    if stored_pins.iter().any(|p| addresses.contains(&p.path)) {
        return Err("Directory is already pinned".to_string());
    }

    // Limit to 20 pinned directories
    if stored_pins.len() >= 20 {
        return Err("Maximum number of pinned directories reached (20)".to_string());
    }

    let dir_name = name.unwrap_or_else(|| {
        resolved_name_opt.unwrap_or_else(|| {
            let parts: Vec<&str> = stored_path
                .split('/')
                .filter(|part| !part.is_empty())
                .collect();
            parts.last().copied().unwrap_or("Unknown").to_string()
        })
    });

    let new_stored = StoredPinnedDirectory {
        name: dir_name.clone(),
        path: stored_path.clone(),
        pinned_at: Utc::now(),
    };

    stored_pins.push(new_stored.clone());
    save_pinned_directories(&stored_pins)?;

    // Notify all windows that pinned directories changed
    let _ = app.emit(PINNED_DIRECTORIES_CHANGED_EVENT, ());

    let (is_git_repo, is_symlink) = compute_pin_metadata(Path::new(&stored_path));

    Ok(PinnedDirectory {
        name: dir_name,
        path: stored_path,
        pinned_at: new_stored.pinned_at,
        is_git_repo,
        is_symlink,
    })
}

#[command]
pub async fn remove_pinned_directory(app: AppHandle, path: String) -> Result<bool, String> {
    let path = expand_path(&path)?.to_string_lossy().to_string();
    // A Google Drive folder may be pinned under any of its addresses.
    let stored = crate::mount_address::stored_address(&path).await;
    let addresses: Vec<String> = std::iter::once(stored.address)
        .chain(stored.also)
        .map(|address| normalize_trailing_slash(&address))
        .collect();

    let _write = PINS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut stored_pins = load_stored_pinned_directories()?;

    let initial_len = stored_pins.len();
    stored_pins.retain(|p| !addresses.contains(&p.path));

    if stored_pins.len() < initial_len {
        save_pinned_directories(&stored_pins)?;
        // Notify all windows that pinned directories changed
        let _ = app.emit(PINNED_DIRECTORIES_CHANGED_EVENT, ());
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Normalize trailing slashes for path comparison, preserving a root's: "/", and a Windows drive's "C:/"
fn normalize_trailing_slash(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    // Without its slash, "C:" is the drive's current folder, not its root.
    if trimmed.is_empty() || (trimmed.len() == 2 && trimmed.ends_with(':')) {
        format!("{trimmed}/")
    } else {
        trimmed.to_string()
    }
}

#[command]
pub fn reorder_pinned_directories(paths: Vec<String>) -> Result<(), String> {
    let _write = PINS_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let current_pins = load_stored_pinned_directories()?;
    let mut reordered = Vec::new();

    // Reorder based on the provided paths list
    for path in paths {
        if let Some(pin) = current_pins.iter().find(|p| p.path == path) {
            reordered.push(pin.clone());
        }
    }

    // Add any missing pins that weren't in the reorder list
    for pin in &current_pins {
        if !reordered.iter().any(|p| p.path == pin.path) {
            reordered.push(pin.clone());
        }
    }

    save_pinned_directories(&reordered)
}

fn save_pinned_directories(pinned_dirs: &[StoredPinnedDirectory]) -> Result<(), String> {
    let path = pinned_directories_path()?;
    let json = serde_json::to_string_pretty(pinned_dirs)
        .map_err(|e| format!("Failed to serialize pinned directories: {}", e))?;

    replace_file(&path, &json).map_err(|e| format!("Failed to write pinned directories: {}", e))
}

// ============================================================================
// Google Drive Integration Commands
// ============================================================================

/// Get all connected Google accounts
// Off the main thread: the first call after an update writes to the keychain, which can wait on the user.
#[command(async)]
pub fn get_google_accounts() -> Result<Vec<GoogleAccountInfo>, String> {
    get_gdrive_accounts()
}

/// Signs in to a Google account in the browser. Adds the account, or updates it when it is already listed.
/// `login_hint` is the email the user is expected to pick.
#[command]
pub async fn add_google_account(login_hint: Option<String>) -> Result<GoogleAccountInfo, String> {
    add_gdrive_account(login_hint).await
}

/// Remove a Google account
#[command]
pub async fn remove_google_account(email: String) -> Result<(), String> {
    remove_gdrive_account(&email).await?;
    // An account added again mounts by itself. The mount belonged to the account that just left.
    crate::mount_helper::forget_mount("gdrive", &email);
    Ok(())
}

/// Result of resolving a Google Drive URL
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveGoogleDriveUrlResult {
    pub email: String,
    pub path: String,
    pub is_folder: bool,
}

/// Resolve a Google Drive URL to a gdrive:// path
/// Tries all connected accounts until one works
#[command]
pub async fn resolve_google_drive_url(url: String) -> Result<ResolveGoogleDriveUrlResult, String> {
    // Check if it's a Google Drive URL
    if !is_google_drive_url(&url) {
        return Err("Not a Google Drive URL".to_string());
    }

    // Parse the URL to get the file/folder ID
    let url_info = parse_google_drive_url(&url)
        .ok_or_else(|| "Could not parse Google Drive URL".to_string())?;

    // Try to resolve the file ID to a path using connected accounts
    let (email, path) = resolve_file_id_to_path(&url_info.id).await?;

    Ok(ResolveGoogleDriveUrlResult {
        email,
        path,
        is_folder: url_info.is_folder,
    })
}

/// Download a Google Drive file to a temporary location and open it
/// Returns the temporary file path
#[command]
pub async fn download_gdrive_file(
    email: String,
    file_id: String,
    file_name: String,
) -> Result<String, String> {
    download_file_to_temp(&email, &file_id, &file_name).await
}

/// Fetch a URL with Google Drive authentication and return as data URL
/// This is used for thumbnail URLs that require authentication
#[command]
pub async fn fetch_gdrive_url(email: String, url: String) -> Result<String, String> {
    fetch_url_with_auth(&email, &url).await
}

/// Get the user's Downloads directory path
#[command]
pub fn get_downloads_dir() -> Result<String, String> {
    dirs::download_dir()
        .map(|p| p.to_string_lossy().to_string())
        .ok_or_else(|| "Could not determine Downloads directory".to_string())
}

/// Get the system temp directory path
#[command]
pub fn get_temp_dir() -> Result<String, String> {
    Ok(std::env::temp_dir().to_string_lossy().to_string())
}

/// Extract a zip file from Google Drive and upload contents back to Google Drive
/// Returns the folder ID of the created folder
#[command]
pub async fn extract_gdrive_archive(
    email: String,
    file_id: String,
    file_name: String,
    destination_folder_id: String,
    create_subfolder: Option<bool>,
) -> Result<String, String> {
    extract_gdrive_zip(
        &email,
        &file_id,
        &file_name,
        &destination_folder_id,
        create_subfolder.unwrap_or(true),
    )
    .await
}

/// Get the folder ID for a Google Drive path
#[command]
pub async fn get_gdrive_folder_id(email: String, path: String) -> Result<String, String> {
    get_folder_id_by_path(&email, &path).await
}

/// Resolve a Google Drive folder ID to a navigable path
/// Tries each account in order until one succeeds
/// Returns (email, path, folder_name) as a tuple
#[command]
pub async fn resolve_gdrive_folder_url(
    folder_id: String,
    accounts: Vec<String>,
) -> Result<(String, String, String), String> {
    resolve_folder_id(&accounts, &folder_id).await
}

// SMB Network Share Commands (macOS/Linux only)
// ============================================================================

/// Get all connected SMB servers
#[cfg(not(target_os = "windows"))]
#[command]
pub fn get_smb_servers() -> Result<Vec<marlin_smb_client::SmbServerInfo>, String> {
    marlin_smb_client::saved_servers(&marlin_smb_client::servers_path()?)
}

/// Get all connected SMB servers (Windows stub - SMB uses native UNC paths)
#[cfg(target_os = "windows")]
#[command]
pub fn get_smb_servers() -> Result<Vec<()>, String> {
    Ok(vec![])
}

/// Add a new SMB server
#[cfg(not(target_os = "windows"))]
#[command]
pub fn add_smb_server(
    hostname: String,
    username: String,
    password: String,
    domain: Option<String>,
) -> Result<marlin_smb_client::SmbServerInfo, String> {
    marlin_smb_client::add_server(
        &marlin_smb_client::servers_path()?,
        hostname,
        username,
        password,
        domain,
    )
}

/// Add a new SMB server (Windows stub)
#[cfg(target_os = "windows")]
#[command]
pub fn add_smb_server(
    _hostname: String,
    _username: String,
    _password: String,
    _domain: Option<String>,
) -> Result<(), String> {
    Err("SMB on Windows uses native UNC paths. Navigate to \\\\server\\share directly.".to_string())
}

/// Remove an SMB server
#[cfg(not(target_os = "windows"))]
#[command]
pub fn remove_smb_server(hostname: String) -> Result<(), String> {
    marlin_smb_client::remove_server(&marlin_smb_client::servers_path()?, &hostname)
}

/// Remove an SMB server (Windows stub)
#[cfg(target_os = "windows")]
#[command]
pub fn remove_smb_server(_hostname: String) -> Result<(), String> {
    Ok(())
}

/// Download an SMB file to a temporary location (for drag-out/open-in-external-app).
/// Returns the temporary file path.
#[cfg(not(target_os = "windows"))]
#[command]
pub async fn download_smb_file(path: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::thumbnails::generators::smb::download_smb_file_sync(&path)
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))?
}

/// Download an SMB file to a temporary location (Windows stub).
#[cfg(target_os = "windows")]
#[command]
pub async fn download_smb_file(_path: String) -> Result<String, String> {
    Err("SMB download not supported on Windows".to_string())
}

// SFTP Server Commands
// ============================================================================

/// List the saved SFTP servers.
#[command]
pub fn get_sftp_servers() -> Result<Vec<marlin_sftp::SftpServerInfo>, String> {
    marlin_sftp::saved_servers(&marlin_sftp::servers_path()?)
}

/// Add a new SFTP server
#[command]
pub async fn add_sftp_server(
    hostname: String,
    port: u16,
    username: String,
    password: Option<String>,
    auth_method: String,
    key_path: Option<String>,
) -> Result<marlin_sftp::SftpServerInfo, String> {
    let server = marlin_sftp::add_server(
        &marlin_sftp::servers_path()?,
        hostname,
        port,
        username,
        password,
        auth_method,
        key_path,
    )?;
    // A pooled session is signed in as the server's old user.
    crate::locations::sftp::pool::drop_connections(&server.hostname, server.port).await;
    Ok(server)
}

/// Remove an SFTP server
#[command]
pub async fn remove_sftp_server(hostname: String, port: u16) -> Result<(), String> {
    marlin_sftp::remove_server(&marlin_sftp::servers_path()?, &hostname, port)?;
    // Drop any cached SFTP sessions for this server
    crate::locations::sftp::pool::drop_connections(&hostname, port).await;
    Ok(())
}

/// Test connection to an SFTP server
#[command]
pub async fn test_sftp_connection(
    hostname: String,
    port: u16,
    username: String,
    password: Option<String>,
    auth_method: String,
    key_path: Option<String>,
) -> Result<bool, String> {
    crate::locations::sftp::pool::test_connection(
        &hostname,
        port,
        &username,
        password.as_deref(),
        &auth_method,
        key_path.as_deref(),
    )
    .await
}

/// The unknown key this SFTP server last sent, until the user trusts it.
#[command]
pub fn get_sftp_unknown_host_key(
    hostname: String,
    port: u16,
) -> Option<crate::locations::sftp::host_key::UnknownHostKey> {
    crate::locations::sftp::host_key::unknown_host_key(&hostname, port)
}

/// Save that key in `~/.ssh/known_hosts`, when `fingerprint` is the one the user was shown.
#[command]
pub fn trust_sftp_host_key(hostname: String, port: u16, fingerprint: String) -> Result<(), String> {
    let known_hosts = marlin_sftp::known_hosts_path()?;
    crate::locations::sftp::host_key::trust_unknown_host_key(
        &hostname,
        port,
        &fingerprint,
        &known_hosts,
    )
}

/// Download an SFTP file to a temporary location (for drag-out/open-in-external-app).
/// Returns the temporary file path.
#[command]
pub async fn download_sftp_file(path: String) -> Result<String, String> {
    crate::locations::sftp::download_sftp_file_to_temp(&path)
        .await
        .map(|p| p.to_string_lossy().to_string())
}

/// Opens the SFTP connect window and waits for the user. `Some(address)` when they connected,
/// `None` when the window closed without a connection or another request took it.
#[command]
pub async fn open_sftp_connect_window(
    app: AppHandle,
    initial_hostname: Option<String>,
    initial_port: Option<u16>,
    initial_username: Option<String>,
) -> Result<Option<String>, String> {
    let build = || {
        let url = tauri::WebviewUrl::App("index.html?view=sftp-connect".into());
        let builder = configure_modal_utility_window(
            &app,
            tauri::WebviewWindowBuilder::new(&app, SFTP_CONNECT_WINDOW_LABEL, url),
        )
        .title("Add SFTP Server")
        .inner_size(460.0, 600.0);

        #[cfg(target_os = "macos")]
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(14.0, 14.0));

        builder
            .build()
            .map_err(|e| format!("Failed to create SFTP connect window: {}", e))
    };
    SFTP_CONNECT_REQUEST
        .ask(
            &app,
            &SFTP_CONNECT_QUEUE,
            build,
            |request_id| SftpConnectInitPayload {
                initial_hostname,
                initial_port,
                initial_username,
                request_id,
            },
        )
        .await
}

/// Close the SFTP connect window
#[command]
pub fn hide_sftp_connect_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SFTP_CONNECT_WINDOW_LABEL) {
        if let Err(err) = window.close() {
            warn!("Failed to close SFTP connect window: {err}");
        }
    }

    SFTP_CONNECT_QUEUE.set_ready(false);
    SFTP_CONNECT_QUEUE.clear_pending();
    Ok(())
}

/// Bring the SFTP connect window to the front, for a read that waits on its request.
#[command]
pub fn show_sftp_connect_window(app: AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(SFTP_CONNECT_WINDOW_LABEL) {
        let _ = window.show();
        let _ = window.set_focus();
    }
    Ok(())
}

/// Mark SFTP connect window as ready
#[command]
pub fn sftp_connect_window_ready(app: AppHandle) -> Result<(), String> {
    SFTP_CONNECT_QUEUE.set_ready(true);
    SFTP_CONNECT_QUEUE.try_emit(&app);
    Ok(())
}

#[command]
pub fn sftp_connect_window_connected(request_id: u64, address: String) -> Result<(), String> {
    SFTP_CONNECT_REQUEST.connect(request_id, address);
    Ok(())
}

/// Mark SFTP connect window as not ready
#[command]
pub fn sftp_connect_window_unready() -> Result<(), String> {
    SFTP_CONNECT_QUEUE.set_ready(false);
    Ok(())
}

// --- Conflict Resolution Window Commands ---

fn show_conflict_window_internal(app: &AppHandle) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(CONFLICT_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }

    let url = tauri::WebviewUrl::App("index.html?view=conflict".into());
    let builder = configure_modal_utility_window(
        app,
        tauri::WebviewWindowBuilder::new(app, CONFLICT_WINDOW_LABEL, url),
    )
    .title("File Conflict")
    .inner_size(520.0, 600.0);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    CONFLICT_QUEUE.set_ready(false);

    let window = builder
        .build()
        .map_err(|e| format!("Failed to create conflict window: {e}"))?;

    // Apply traffic light position via decorum plugin so it matches the
    // global on_window_event handler in lib.rs (which reapplies on focus).
    #[cfg(target_os = "macos")]
    {
        use tauri_plugin_decorum::WebviewWindowExt;
        let _ = window.set_traffic_lights_inset(16.0, 24.0);
    }

    // Drop the oneshot sender when the window is actually destroyed.
    // This handles all close scenarios (Cancel button, OS close, app quit)
    // without being affected by React StrictMode's development double-mount.
    window.on_window_event(|event| {
        if matches!(event, tauri::WindowEvent::Destroyed) {
            if let Ok(mut guard) = CONFLICT_SENDER.lock() {
                guard.take();
            }
            if let Ok(mut p) = CONFLICT_PENDING_PAYLOAD.lock() {
                *p = None;
            }
        }
    });

    Ok(())
}

#[command]
pub fn conflict_window_ready(app: AppHandle) -> Result<(), String> {
    CONFLICT_QUEUE.set_ready(true);
    CONFLICT_QUEUE.try_emit(&app);

    // Re-deliver the pending payload directly. This handles React StrictMode's
    // development double-mount: the queue payload is consumed on first mount,
    // then the component unmounts and remounts without receiving it again.
    // Re-emitting is idempotent (Zustand setConflict overwrites with same data).
    if let Ok(guard) = CONFLICT_PENDING_PAYLOAD.lock() {
        if let Some(ref payload) = *guard {
            if let Some(window) = app.get_webview_window(CONFLICT_WINDOW_LABEL) {
                let _ = window.emit(CONFLICT_INIT_EVENT, payload);
            }
        }
    }

    Ok(())
}

#[command]
pub fn conflict_window_unready() -> Result<(), String> {
    CONFLICT_QUEUE.set_ready(false);
    // NOTE: We intentionally do NOT drop the sender here. React StrictMode
    // double-mounts effects in development (mount→unmount→remount), and
    // dropping the sender during the fake unmount would cancel the conflict.
    // The sender is dropped by the window's Destroyed event handler instead.
    Ok(())
}

#[command]
pub fn resolve_conflict(resolution: ConflictResolution) -> Result<(), String> {
    // Validate that the resolution matches the pending conflict
    {
        let guard = CONFLICT_PENDING_PAYLOAD
            .lock()
            .map_err(|e| format!("Lock failed: {e}"))?;
        if let Some(ref pending) = *guard {
            if pending.conflict_id != resolution.conflict_id {
                return Err(format!(
                    "Conflict ID mismatch: expected {}, got {}",
                    pending.conflict_id, resolution.conflict_id
                ));
            }
        }
    }

    let sender = {
        let mut guard = CONFLICT_SENDER
            .lock()
            .map_err(|e| format!("Lock failed: {e}"))?;
        guard.take()
    };
    match sender {
        Some(tx) => {
            let _ = tx.send(resolution);
            Ok(())
        }
        None => Err("No pending conflict to resolve".to_string()),
    }
}

/// Build a ConflictFileInfo from local file metadata.
fn build_local_conflict_info(path: &Path) -> Result<ConflictFileInfo, String> {
    // A link whose target is gone has no followed metadata. The link itself is the item at the name.
    let meta = fs::metadata(path)
        .or_else(|_| fs::symlink_metadata(path))
        .map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    let modified = meta
        .modified()
        .map(|t| {
            let dt: DateTime<Utc> = t.into();
            dt.to_rfc3339()
        })
        .unwrap_or_default();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_string());
    Ok(ConflictFileInfo {
        name,
        path: path.to_string_lossy().to_string(),
        size: meta.len(),
        modified,
        is_directory: meta.is_dir(),
        extension,
    })
}

/// Ask the user how to resolve a file conflict via the conflict dialog window.
/// Creates a oneshot channel, stores the sender globally, emits the payload to
/// the conflict window, and awaits the user's response.
async fn ask_user_about_conflict(
    app: &AppHandle,
    source: ConflictFileInfo,
    destination: ConflictFileInfo,
    conflict_index: usize,
    remaining: usize,
    operation: &str,
) -> Result<ConflictResolution, String> {
    let conflict_id = Uuid::new_v4().to_string();
    let (tx, rx) = tokio::sync::oneshot::channel::<ConflictResolution>();

    // Store the sender
    {
        let mut guard = CONFLICT_SENDER
            .lock()
            .map_err(|e| format!("Lock failed: {e}"))?;
        *guard = Some(tx);
    }

    // Show/create the conflict window
    show_conflict_window_internal(app)?;

    // Emit the conflict payload
    let payload = ConflictPayload {
        conflict_id,
        source,
        destination,
        conflict_index,
        remaining_items: remaining,
        operation: operation.to_string(),
    };

    // Store for re-delivery on React StrictMode remount
    if let Ok(mut p) = CONFLICT_PENDING_PAYLOAD.lock() {
        *p = Some(payload.clone());
    }

    CONFLICT_QUEUE.queue(app, payload);

    // Wait for user response (blocks until user picks an action or closes window)
    rx.await.map_err(|_| "CONFLICT_CANCELLED".to_string())
}

/// Hide the conflict dialog window.
fn hide_conflict_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(CONFLICT_WINDOW_LABEL) {
        let _ = window.close();
    }
    CONFLICT_QUEUE.set_ready(false);
    CONFLICT_QUEUE.clear_pending();
    if let Ok(mut p) = CONFLICT_PENDING_PAYLOAD.lock() {
        *p = None;
    }
}

/// Whether `name` is one name on this computer: joined to a folder, it adds exactly one part. So it
/// is not empty, `.`, or `..`, and has no `/`. On Windows it also has no `\` and no drive prefix
/// such as `D:`.
fn is_one_name(name: &str) -> bool {
    Path::new(name).file_name() == Some(OsStr::new(name))
}

/// The name a conflict's Rename gives the item: one name, used as typed. A name that is not one
/// name on this computer, or that has a control character, is refused, so the item never gets
/// part of what was typed.
fn checked_conflict_name(name: &str) -> Result<String, String> {
    if !is_one_name(name) || name.chars().any(|ch| ch.is_control()) {
        return Err(format!("Invalid file name: '{name}'"));
    }
    Ok(name.to_string())
}

/// Where a local paste puts one item.
#[derive(Debug)]
pub(crate) enum Placement {
    /// Nowhere: the item stays where it is.
    Skip,
    /// At a path where nothing is.
    TransferTo(PathBuf),
    /// In place of the item at the path, which keeps its name until the new one is whole.
    ReplaceAt(PathBuf),
    /// Into the folder at the path, entry by entry.
    MergeInto(PathBuf),
}

/// Where a local paste puts the item at `source_path` when `name` is taken in `dest_dir`, by the user's answer to the conflict.
pub(crate) fn local_conflict_placement(
    action: &ConflictAction,
    custom_name: Option<&str>,
    source_path: &Path,
    dest_dir: &Path,
    name: &str,
    kind: fs_utils::Transfer,
) -> Result<Placement, String> {
    match action {
        ConflictAction::Skip => Ok(Placement::Skip),
        ConflictAction::Replace => Ok(Placement::ReplaceAt(dest_dir.join(name))),
        ConflictAction::Rename => {
            let raw_name = custom_name.ok_or("Rename requires a custom name")?;
            let safe_name = checked_conflict_name(raw_name)?;
            let dest_path = dest_dir.join(&safe_name);
            if path_taken(&dest_path)? {
                return Err(format!("A file named '{safe_name}' already exists"));
            }
            Ok(Placement::TransferTo(dest_path))
        }
        // Directory merge: recursively combine contents. Only real folders on both sides: a merge through a link would move or fill the folder the link points to.
        ConflictAction::Merge
            if fs::symlink_metadata(source_path).is_ok_and(|metadata| metadata.is_dir())
                && fs::symlink_metadata(dest_dir.join(name))
                    .is_ok_and(|metadata| metadata.is_dir()) =>
        {
            let dest_path = dest_dir.join(name);
            let source_canon =
                fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
            let dest_canon = fs::canonicalize(&dest_path).unwrap_or_else(|_| dest_path.clone());
            // Checked before anything moves: inside the merge, the entry that holds the destination would fail only after the entries before it moved.
            if dest_canon.starts_with(&source_canon) {
                return Err(format!("Cannot {} {name} into itself", kind.verb()));
            }
            Ok(Placement::MergeInto(dest_path))
        }
        // Merge on files (or non-matching dirs) falls back to KeepBoth
        ConflictAction::Merge | ConflictAction::KeepBoth => Ok(Placement::TransferTo(
            allocate_unique_path(dest_dir, name, Some(source_path))?,
        )),
    }
}

/// Copies or moves `source` where `placement` puts it, and returns where it landed and how many Google Drive link files a move kept, or `None` for `Skip`. It blocks, so the paste runs it on a blocking thread.
pub(crate) fn place_local_item(
    source: &Path,
    placement: Placement,
    kind: fs_utils::Transfer,
) -> Result<Option<fs_utils::Transferred>, String> {
    match placement {
        Placement::Skip => Ok(None),
        Placement::TransferTo(to) => Ok(Some(fs_utils::transfer(source, &to, kind)?)),
        Placement::ReplaceAt(to) => Ok(Some(fs_utils::replace(source, &to, kind)?)),
        Placement::MergeInto(to) => {
            let links_kept = merge_local_directory(source, &to, kind)?;
            if kind == fs_utils::Transfer::Move {
                // Only an empty folder goes: an entry the merge left keeps it.
                let _ = fs::remove_dir(source);
            }
            Ok(Some(fs_utils::Transferred {
                path: to,
                links_kept,
            }))
        }
    }
}

/// Removes the local source of a file a cut uploaded to a remote folder. A Google Drive link file stays: removing it would trash the Google Doc it stands for (decision 0009, choice 8). Returns whether it stayed for that reason.
fn remove_uploaded_source(local_path: &Path) -> Result<bool, String> {
    let failed = |e: std::io::Error| format!("Uploaded but failed to delete source: {e}");
    let metadata = fs::symlink_metadata(local_path).map_err(failed)?;
    if fs_utils::drive_link_name(local_path, &metadata).is_some() {
        return Ok(true);
    }
    fs::remove_file(local_path).map_err(failed)?;
    Ok(false)
}

/// Merges `source` into the folder `dest`: a subfolder whose name is a folder in `dest` merges into it, and every other entry is copied or moved there with `transfer`, and returns how many Google Drive link files the moves kept.
pub(crate) fn merge_local_directory(
    source: &Path,
    dest: &Path,
    kind: fs_utils::Transfer,
) -> Result<usize, String> {
    let entries = fs::read_dir(source)
        .map_err(|e| format!("Failed to read directory {}: {e}", source.display()))?;
    let source_metadata = fs::symlink_metadata(source)
        .map_err(|e| format!("Failed to read directory {}: {e}", source.display()))?;
    let mut links_kept = 0usize;

    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read entry: {e}"))?;
        let entry_path = entry.path();
        let entry_name = entry.file_name().to_string_lossy().to_string();
        let dest_path = dest.join(&entry_name);

        let file_type = entry
            .file_type()
            .map_err(|e| format!("Failed to get file type: {e}"))?;
        // Each entry moves on its own, so the device each `transfer` starts from is the entry's: the merge asks for its folder.
        if kind == fs_utils::Transfer::Move && file_type.is_dir() {
            let metadata = entry
                .metadata()
                .map_err(|e| format!("Failed to read {}: {e}", entry_path.display()))?;
            fs_utils::refuse_other_volume(
                &entry_path,
                &metadata,
                fs_utils::device(&source_metadata),
            )?;
        }

        // A folder merges only into a real folder, never through a link.
        if file_type.is_dir()
            && fs::symlink_metadata(&dest_path).is_ok_and(|metadata| metadata.is_dir())
        {
            links_kept += merge_local_directory(&entry_path, &dest_path, kind)?;
            if kind == fs_utils::Transfer::Move {
                let _ = fs::remove_dir(&entry_path);
            }
            continue;
        }
        // A taken name gets a free numbered name, as Keep Both does.
        let target = if path_taken(&dest_path)? {
            allocate_unique_path(dest, &entry_name, Some(&entry_path))?
        } else {
            dest_path
        };
        links_kept += fs_utils::transfer(&entry_path, &target, kind)?.links_kept;
    }

    Ok(links_kept)
}

/// Returns the platform-specific label for the file properties menu item.
fn get_file_properties_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Get Info"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Properties"
    }
}

/// Maximum number of property windows to open at once to avoid process storms.
const MAX_PROPERTIES_WINDOWS: usize = 10;

/// Open the native OS properties/info dialog for the given file paths.
#[command]
pub async fn show_file_properties(paths: Vec<String>) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No paths provided".to_string());
    }

    // Reject non-local paths (defense in depth — frontend also filters these)
    for p in &paths {
        if p.contains("://") {
            return Err(format_error(
                error_codes::EPERM,
                "File properties is only supported for local files.",
            ));
        }
    }

    #[cfg(target_os = "macos")]
    {
        for path in paths.iter().take(MAX_PROPERTIES_WINDOWS) {
            let expanded = expand_path(path)?;
            let posix = expanded.to_string_lossy().to_string();
            // Pass the path via a separate -e argument to avoid AppleScript injection.
            // The first -e sets a variable, the second uses it — no string interpolation
            // of user data into the script body.
            OsCommand::new("osascript")
                .args([
                    "-e",
                    &format!("set posixPath to \"{}\"", posix.replace('\\', "\\\\").replace('"', "\\\"")),
                    "-e",
                    "tell application \"Finder\" to open information window of (POSIX file posixPath as alias)",
                ])
                .spawn()
                .map_err(|e| {
                    format_error(
                        error_codes::EOPEN,
                        &format!("Failed to open Get Info: {}", e),
                    )
                })?;
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{
            ShellExecuteExW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW,
        };

        for path in paths.iter().take(MAX_PROPERTIES_WINDOWS) {
            let expanded = expand_path(path)?;
            let path_wide: Vec<u16> = expanded
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let verb: Vec<u16> = OsString::from("properties")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_INVOKEIDLIST,
                hwnd: HWND::default(),
                lpVerb: PCWSTR(verb.as_ptr()),
                lpFile: PCWSTR(path_wide.as_ptr()),
                lpParameters: PCWSTR::null(),
                lpDirectory: PCWSTR::null(),
                nShow: 1, // SW_SHOWNORMAL
                ..Default::default()
            };

            unsafe {
                ShellExecuteExW(&mut info).map_err(|e| {
                    format_error(
                        error_codes::EOPEN,
                        &format!("Failed to open Properties: {}", e),
                    )
                })?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_lowercase();

        for path in paths.iter().take(MAX_PROPERTIES_WINDOWS) {
            let expanded = expand_path(path)?;
            // Encode commas as %2C since dbus-send uses commas as array delimiters
            let file_uri = Url::from_file_path(&expanded)
                .map_err(|_| format_error(error_codes::EOPEN, "Failed to build file URI"))?
                .to_string()
                .replace(',', "%2C");

            let result = if desktop.contains("kde") {
                OsCommand::new("kioclient5")
                    .args(["exec", &format!("properties:{}", file_uri)])
                    .spawn()
            } else {
                // Use the freedesktop FileManager1 DBus interface
                // (works for GNOME/Nautilus, Cinnamon/Nemo, MATE/Caja, and others)
                OsCommand::new("dbus-send")
                    .args([
                        "--session",
                        "--dest=org.freedesktop.FileManager1",
                        "--type=method_call",
                        "/org/freedesktop/FileManager1",
                        "org.freedesktop.FileManager1.ShowItemProperties",
                        &format!("array:string:{}", file_uri),
                        "string:",
                    ])
                    .spawn()
            };

            if let Err(e) = result {
                warn!(
                    "Failed to launch properties for '{}': {}",
                    expanded.display(),
                    e
                );
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(format_error(
            error_codes::EOPEN,
            "File properties dialog is not supported on this platform.",
        ))
    }
}

/// Download a single remote file to a local temp path.
async fn download_single_to_temp(path: &str) -> Result<std::path::PathBuf, String> {
    use std::path::PathBuf;

    if path.starts_with("gdrive://") {
        let (email, drive_path) = crate::locations::gdrive::parse_gdrive_uri(path)?;
        let file_name = drive_path.rsplit('/').next().unwrap_or_default();
        let file_id = get_file_id_by_path(&email, &drive_path).await?;
        let temp_str = download_file_to_temp(&email, &file_id, file_name).await?;
        Ok(PathBuf::from(temp_str))
    } else if path.starts_with("smb://") {
        let smb_path = path.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            crate::thumbnails::generators::smb::download_smb_file_sync(&smb_path)
        })
        .await
        .map_err(|e| format!("Task join error: {e}"))?
    } else if path.starts_with("sftp://") {
        crate::locations::sftp::download_sftp_file_to_temp(path).await
    } else if path.starts_with("archive://") {
        crate::locations::archive::extract_archive_entry_to_temp(path).await
    } else {
        // Already a local path — no download needed
        Ok(PathBuf::from(path))
    }
}

/// Download remote files to a temp directory and copy the temp paths to the OS clipboard.
/// This bridges remote file providers (GDrive, SMB, SFTP) and archives with the native clipboard so
/// paste works across windows and into external apps (Finder/Explorer).
/// A cut remembers which item each temp copy stands for, and the size and modified time each remote
/// item had when its copy was downloaded, so a paste in any window deletes an original only while
/// it is unchanged.
///
/// Downloads run concurrently (up to 4 at a time) for better performance with multiple files.
#[command]
pub async fn download_and_copy_to_clipboard(
    app: AppHandle,
    paths: Vec<String>,
    is_cut: bool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("No paths provided".into());
    }

    if is_cut && paths.iter().any(|path| path.starts_with("archive://")) {
        return Err("Files inside an archive cannot be cut. Copy them instead.".into());
    }

    let total = paths.len();
    let _ = app.emit(
        "clipboard:download_progress",
        serde_json::json!({ "current": 0, "total": total }),
    );

    // Download all files concurrently (bounded to 4 at a time to avoid overwhelming servers)
    let mut join_set = tokio::task::JoinSet::new();
    let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
    for (i, path) in paths.into_iter().enumerate() {
        let limit = limit.clone();
        join_set.spawn(async move {
            let _permit = limit.acquire_owned().await;
            // Read before the download, so a change while the copy is coming down counts.
            let stamp = if is_cut && path.contains("://") {
                let started = Utc::now();
                match get_file_metadata(LocationInput::Raw(path.clone())).await {
                    Ok(item) => Some(crate::clipboard::Stamp::new(
                        item.size,
                        item.modified,
                        started,
                    )),
                    Err(err) => return (i, Err(err)),
                }
            } else {
                None
            };
            let result = download_single_to_temp(&path).await.map(|local_path| {
                crate::clipboard::Written {
                    path: local_path.to_string_lossy().into_owned(),
                    item: crate::clipboard::CutItem { path, stamp },
                }
            });
            (i, result)
        });
    }

    // Collect results in original order
    let mut indexed_results = Vec::with_capacity(total);
    while let Some(join_result) = join_set.join_next().await {
        indexed_results.push(join_result.map_err(|e| format!("Task join error: {e}"))?);
    }
    indexed_results.sort_by_key(|(i, _)| *i);

    let mut entries = Vec::with_capacity(total);
    for (i, result) in indexed_results {
        entries.push(result?);
        let _ = app.emit(
            "clipboard:download_progress",
            serde_json::json!({ "current": i + 1, "total": total }),
        );
    }

    // Write temp paths to the OS clipboard
    tokio::task::spawn_blocking(move || {
        crate::clipboard::put_files_on_clipboard(entries, is_cut)
    })
    .await
    .map_err(|e| format!("Task join error: {e}"))??;

    Ok(())
}

#[cfg(test)]
mod git_status_tests {
    use super::{compute_git_status, normalize_remote_url};
    use git2::{Repository, Signature};
    use std::fs::{self, File};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    fn committed_repo(dir: &Path) -> Repository {
        let repo = Repository::init(dir).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        fs::write(dir.join("proof.txt"), "proof").unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("proof.txt")).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let author = Signature::now("Test", "test@example.com").unwrap();
        repo.commit(Some("HEAD"), &author, &author, "first", &tree, &[])
            .unwrap();
        drop(tree);
        repo
    }

    #[test]
    fn status_links_to_the_upstream_branch_without_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let repo = committed_repo(dir.path());
        repo.remote(
            "origin",
            "https://test:placeholder@github.example.test/acme/origin.git",
        )
        .unwrap();
        repo.remote(
            "team/fork",
            "https://test:placeholder@github.example.test/acme/fork.git",
        )
        .unwrap();
        let head = repo.head().unwrap();
        let branch = head.shorthand().unwrap();
        let mut config = repo.config().unwrap();
        let remote_key = format!("branch.{branch}.remote");
        let merge_key = format!("branch.{branch}.merge");
        config.set_str(&remote_key, "team/fork").unwrap();
        config
            .set_str(&merge_key, "refs/heads/release-other")
            .unwrap();
        let assert_links = |remote_url: &str, remote_branch: Option<&str>| {
            let status = compute_git_status(dir.path()).unwrap().unwrap();
            assert_eq!(status.branch.as_deref(), Some(branch));
            assert_eq!(status.remote_url.as_deref(), Some(remote_url));
            assert_eq!(
                status.remote_branch_url,
                remote_branch.map(|name| format!("{remote_url}/tree/{name}"))
            );
        };

        // Nothing is fetched yet, so the remote-tracking ref does not exist.
        assert_links(
            "https://github.example.test/acme/fork",
            Some("release-other"),
        );

        repo.reference(
            "refs/remotes/team/fork/release-other",
            head.target().unwrap(),
            false,
            "fetch",
        )
        .unwrap();
        assert_links(
            "https://github.example.test/acme/fork",
            Some("release-other"),
        );

        // A tag has no branch page.
        config.set_str(&merge_key, "refs/tags/v1").unwrap();
        assert_links("https://github.example.test/acme/fork", None);

        // The upstream is a branch of this repository.
        config.set_str(&remote_key, ".").unwrap();
        config
            .set_str(&merge_key, "refs/heads/release-other")
            .unwrap();
        assert_links("https://github.example.test/acme/origin", Some(branch));

        // `gh pr checkout` can store the fork's URL instead of a remote name.
        config
            .set_str(
                &remote_key,
                "https://test:placeholder@github.example.test/acme/direct.git",
            )
            .unwrap();
        assert_links(
            "https://github.example.test/acme/direct",
            Some("release-other"),
        );

        config.remove(&remote_key).unwrap();
        config.remove(&merge_key).unwrap();
        assert_links("https://github.example.test/acme/origin", Some(branch));
    }

    #[test]
    fn remote_urls_become_safe_web_links() {
        for (raw, expected) in [
            (
                "https://test:placeholder@example.org/user/repo.git?token=x#y",
                Some("https://example.org/user/repo"),
            ),
            (
                "http://example.org:8080/user/repo.git/",
                Some("http://example.org:8080/user/repo"),
            ),
            (
                "https://example.org:8443/a/b/repo",
                Some("https://example.org:8443/a/b/repo"),
            ),
            (
                "ssh://git@example.org:2222/user/repo.git",
                Some("https://example.org/user/repo"),
            ),
            (
                "ssh://example.org/user/repo",
                Some("https://example.org/user/repo"),
            ),
            (
                "git://example.org:9418/user/repo.git",
                Some("https://example.org/user/repo"),
            ),
            (
                "git@example.org:user/repo.git",
                Some("https://example.org/user/repo"),
            ),
            ("https://example.org", None),
            ("https://example.org/.git", None),
            ("git@example.org:", None),
            ("https:///user/repo", None),
            ("git@:user/repo", None),
            ("https://exa mple.org/user/repo", None),
            ("file:///srv/repo.git", None),
            ("/srv/repo.git", None),
            ("", None),
        ] {
            assert_eq!(normalize_remote_url(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn only_a_checked_out_commit_is_detached() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        repo.set_head("refs/heads/trunk").unwrap();
        repo.remote("origin", "git@github.example.test:acme/origin.git")
            .unwrap();

        let status = compute_git_status(dir.path()).unwrap().unwrap();
        assert!(!status.detached);
        assert_eq!(status.branch.as_deref(), Some("trunk"));
        assert_eq!(
            status.remote_branch_url.as_deref(),
            Some("https://github.example.test/acme/origin/tree/trunk")
        );

        let dir = tempfile::tempdir().unwrap();
        let repo = committed_repo(dir.path());
        repo.remote("origin", "git@github.example.test:acme/origin.git")
            .unwrap();
        let commit = repo.head().unwrap().target().unwrap();
        repo.set_head_detached(commit).unwrap();

        let status = compute_git_status(dir.path()).unwrap().unwrap();
        assert!(status.detached);
        assert_eq!(status.branch.as_deref(), Some("HEAD"));
        assert_eq!(
            status.remote_branch_url,
            Some(format!(
                "https://github.example.test/acme/origin/commit/{commit}"
            ))
        );
    }

    #[test]
    fn reading_status_leaves_the_index_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let repo = committed_repo(dir.path());
        // Change the file time without changing its contents.
        File::options()
            .write(true)
            .open(dir.path().join("proof.txt"))
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
            .unwrap();
        let index = repo.path().join("index");
        let before = fs::read(&index).unwrap();

        let status = compute_git_status(dir.path()).unwrap().unwrap();

        assert!(!status.dirty);
        assert!(!status.has_untracked);
        assert_eq!(fs::read(&index).unwrap(), before);
    }
}

#[cfg(test)]
mod zip_tests {
    use super::{collect_local_zip_entries, extract_zip_contents};
    use std::fs;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{ZipArchive, ZipWriter};

    #[test]
    fn zip_extraction_creates_directories_and_skips_unsafe_paths() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("output");
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.add_directory("empty/", options).unwrap();
        writer.start_file("folder/café.txt", options).unwrap();
        writer.write_all(b"contents").unwrap();
        writer.start_file("../escape.txt", options).unwrap();
        writer.write_all(b"unsafe").unwrap();
        let mut archive = ZipArchive::new(writer.finish().unwrap()).unwrap();
        let mut extracted_entries = Vec::new();

        extract_zip_contents(&mut archive, &output, |name| {
            extracted_entries.push(name.to_string());
        })
        .unwrap();

        assert!(output.join("empty").is_dir());
        assert_eq!(
            fs::read(output.join("folder/café.txt")).unwrap(),
            b"contents"
        );
        assert_eq!(extracted_entries, ["folder/café.txt"]);
        assert!(!temp.path().join("escape.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_follows_a_selected_folder_link_but_skips_links_inside_it() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let nested = target.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(target.join("a.txt"), b"a").unwrap();
        fs::write(nested.join("b.txt"), b"b").unwrap();
        fs::write(target.join(".DS_Store"), b"junk").unwrap();
        symlink(target.join("a.txt"), target.join("inner_link.txt")).unwrap();
        symlink(&nested, target.join("nested_link")).unwrap();

        let root_link = temp.path().join("linked");
        symlink(&target, &root_link).unwrap();
        let roots = [root_link];
        for (strip_root, expected) in [
            (true, ["a.txt", "nested/b.txt"]),
            (false, ["linked/a.txt", "linked/nested/b.txt"]),
        ] {
            let (entries, empty_dirs) = collect_local_zip_entries(&roots, strip_root).unwrap();
            let mut names: Vec<_> = entries.into_iter().map(|entry| entry.zip_path).collect();
            names.sort();
            assert_eq!(names, expected);
            assert!(empty_dirs.is_empty());
        }

        let file_link = temp.path().join("file_link.txt");
        symlink(target.join("a.txt"), &file_link).unwrap();
        let (entries, empty_dirs) = collect_local_zip_entries(&[file_link], false).unwrap();
        assert!(entries.is_empty() && empty_dirs.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_keeps_a_selected_empty_folder_link_with_another_file() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let empty = temp.path().join("empty_target");
        fs::create_dir(&empty).unwrap();
        let empty_link = temp.path().join("empty_link");
        symlink(&empty, &empty_link).unwrap();
        let file = temp.path().join("note.txt");
        fs::write(&file, b"note").unwrap();

        let (entries, empty_dirs) = collect_local_zip_entries(&[empty_link, file], false).unwrap();
        let names: Vec<_> = entries.into_iter().map(|entry| entry.zip_path).collect();
        assert_eq!(names, ["note.txt"]);
        assert_eq!(empty_dirs, ["empty_link"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_rejects_a_special_file_instead_of_reading_it() {
        use std::os::unix::net::UnixListener;

        let temp = tempfile::tempdir().unwrap();
        let socket_path = temp.path().join("pipe.sock");
        let _listener = UnixListener::bind(&socket_path).unwrap();

        let err = collect_local_zip_entries(std::slice::from_ref(&socket_path), false).unwrap_err();
        assert!(err.contains(&socket_path.display().to_string()), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_open_rejects_a_regular_file_replaced_by_a_fifo() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::mpsc;
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("note.txt");
        fs::write(&path, b"hello").unwrap();

        let (entries, empty_dirs) =
            collect_local_zip_entries(std::slice::from_ref(&path), false).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(empty_dirs.is_empty());

        fs::remove_file(&path).unwrap();
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);

        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(entries[0].open_regular_file());
        });

        let Ok(result) = receiver.recv_timeout(Duration::from_secs(5)) else {
            // Release a blocked reader before failing the test.
            let _ = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path);
            panic!("opening the pipe did not return");
        };
        assert_eq!(
            result.unwrap_err(),
            format!(
                "Cannot compress {} because it is a special file",
                path.display()
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_zip_open_rejects_a_file_whose_parent_dir_was_replaced_by_a_symlink() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let sub = root.join("sub");
        let note = sub.join("note.txt");
        fs::create_dir_all(&sub).unwrap();
        fs::write(&note, b"original").unwrap();

        let (entries, _) = collect_local_zip_entries(&[root], false).unwrap();
        fs::rename(&sub, temp.path().join("moved")).unwrap();
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("note.txt"), b"replacement").unwrap();
        symlink(&other, &sub).unwrap();

        let err = entries[0].open_regular_file().unwrap_err();
        assert_eq!(
            err,
            format!(
                "Cannot compress {} because it changed before it was opened",
                note.display()
            )
        );
    }

    #[test]
    fn a_zip_walk_error_names_the_missing_path_and_the_os_error() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        let expected = fs::metadata(&missing).unwrap_err();

        let err = collect_local_zip_entries(std::slice::from_ref(&missing), false).unwrap_err();
        assert_eq!(
            err,
            format!("Failed to walk {}: {expected}", missing.display())
        );
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod rar_tests {
    use super::extract_rar_contents;
    use std::fs;
    use std::path::Path;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rar/sample.rar");
    // Holds `volumes.part1.rar` and `volumes.part2.rar`, one archive in two volumes.
    const VOLUMES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rar");

    #[test]
    fn rar_extraction_writes_every_entry() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("output");
        fs::create_dir(&output).unwrap();
        let mut seen = Vec::new();

        extract_rar_contents(Path::new(FIXTURE), &output, |name| {
            seen.push(name.to_string());
        })
        .unwrap();

        assert_eq!(fs::read(output.join("notes.txt")).unwrap(), b"top level\n");
        assert_eq!(
            fs::read(output.join("folder/inner.txt")).unwrap(),
            b"inside folder\n"
        );
        assert!(seen.iter().any(|name| name == "notes.txt"));
        assert!(seen.iter().any(|name| name == "folder/inner.txt"));
    }

    #[test]
    fn rar_extraction_refuses_a_later_volume() {
        let temp = tempfile::tempdir().unwrap();
        let later = Path::new(VOLUMES).join("volumes.part2.rar");

        let err = extract_rar_contents(&later, temp.path(), |_| {}).unwrap_err();

        assert!(
            err.contains("Multi-volume RAR archive") && err.contains("volumes.part1.rar"),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn rar_extraction_takes_a_name_that_ends_in_digits() {
        let temp = tempfile::tempdir().unwrap();
        let copy = temp.path().join("report.2024.rar");
        fs::copy(FIXTURE, &copy).unwrap();
        let output = temp.path().join("output");
        fs::create_dir(&output).unwrap();

        extract_rar_contents(&copy, &output, |_| {}).unwrap();

        assert_eq!(fs::read(output.join("notes.txt")).unwrap(), b"top level\n");
    }
}

#[cfg(all(test, unix))]
mod conflict_tests {
    use super::build_local_conflict_info;

    #[test]
    fn a_link_whose_target_is_gone_is_described_as_the_link() {
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("gone");
        std::os::unix::fs::symlink("missing", &link).unwrap();

        let info = build_local_conflict_info(&link).unwrap();

        assert!(!info.is_directory);
    }
}

#[cfg(test)]
mod trash_tests {
    use super::{has_os_trash, NoTrash};
    use crate::fs_utils::FsInfo;

    #[test]
    fn only_a_remote_filesystem_has_no_os_trash() {
        let on = |fs_type: &str, is_network_or_fuse| FsInfo {
            volume: 1,
            fs_type: fs_type.to_string(),
            is_network_or_fuse,
        };
        // Outside every home folder, so the Linux home rule has no say.
        let place = std::path::Path::new("/");

        assert!(has_os_trash(place, &on("apfs", false)));
        assert!(has_os_trash(place, &on("ext4", false)));
        assert!(has_os_trash(place, &on("fuseblk", true)));
        assert!(!has_os_trash(place, &on("nfs4", true)));
        assert!(!has_os_trash(place, &on("smbfs", true)));
        assert!(!has_os_trash(place, &on("fuse.marlin", true)));
        assert!(!has_os_trash(place, &on("macfuse", true)));
    }

    #[test]
    fn several_folders_get_the_answer_that_warns_the_most() {
        use NoTrash::{GoogleDrive, Remote};

        assert_eq!(NoTrash::of(&[]), None);
        assert_eq!(NoTrash::of(&[None, None]), None);
        assert_eq!(NoTrash::of(&[Some(Remote)]), Some(Remote));
        assert_eq!(
            NoTrash::of(&[Some(GoogleDrive), Some(GoogleDrive)]),
            Some(GoogleDrive)
        );
        // Today's callers pass one folder's items, so these mixes do not happen. Each gets the answer that warns the most.
        assert_eq!(NoTrash::of(&[Some(GoogleDrive), Some(Remote)]), Some(Remote));
        assert_eq!(NoTrash::of(&[None, Some(Remote)]), Some(Remote));
        assert_eq!(NoTrash::of(&[None, Some(GoogleDrive)]), Some(Remote));
    }

    #[cfg(target_os = "linux")]
    #[ignore = "mounts for real: run src-tauri/test-in-docker.sh"]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_trash_in_a_fuse_mount_asks_and_leaves_no_trash_folder() {
        use std::sync::Arc;

        use marlin_vfs::Provider;

        let memory = Arc::new(marlin_vfs::MemoryProvider::new());
        memory.add_file(&memory.root(), "a.txt", b"aaa");
        let spool = tempfile::tempdir().unwrap();
        let vfs = Arc::new(
            marlin_vfs::Vfs::new(
                memory.clone(),
                marlin_vfs::POSIX,
                marlin_vfs::Options::default(),
            )
            .take_writes(marlin_vfs::Spool {
                folder: spool.path().to_path_buf(),
                limit: 1024 * 1024 * 1024,
                stays_local: marlin_fuse::stays_local,
            })
            .unwrap(),
        );
        tokio::spawn(Arc::clone(&vfs).run_uploads());

        let dir = tempfile::tempdir().unwrap();
        let point = dir.path().join("mnt");
        std::fs::create_dir(&point).unwrap();
        let mut mount = marlin_fuse::mount(vfs, &point).await.unwrap();

        let file = point.join("a.txt");
        let answer = super::trash_items(
            &super::TrashUndoState::default(),
            vec![file.to_string_lossy().into_owned()],
        )
        .await
        .unwrap();
        assert_eq!(answer.no_trash, Some(NoTrash::Remote));
        assert!(answer.trashed.is_empty());
        assert!(answer.undo_token.is_none());
        assert!(file.exists());

        // The mount point, selected in the local folder that holds it.
        let refused = super::trash_items(
            &super::TrashUndoState::default(),
            vec![point.to_string_lossy().into_owned()],
        )
        .await
        .unwrap_err();
        assert!(refused.ends_with("it is another drive or volume, so it was left in place"));

        let top_names: Vec<String> = std::fs::read_dir(&point)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            top_names.iter().all(|name| !name.starts_with(".Trash")),
            "{top_names:?}"
        );
        let listed = memory.list(&memory.root()).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["a.txt"]
        );

        let home = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
        let link = home.path().join("link-to-a.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let answer = super::trash_items(
            &super::TrashUndoState::default(),
            vec![link.to_string_lossy().into_owned()],
        )
        .await
        .unwrap();
        assert_eq!(answer.no_trash, None);
        assert!(answer.undo_token.is_some());
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(file.exists());

        mount.unmount().await.unwrap();
    }
}

#[cfg(test)]
mod connect_window_tests {
    use super::ConnectWindowRequest;
    use tokio::sync::oneshot::error::TryRecvError;

    #[tokio::test]
    async fn a_newer_request_ends_the_older_one_with_nothing() {
        let requests = ConnectWindowRequest::new();
        let (_first_id, first) = requests.start();
        let (second_id, second) = requests.start();

        assert!(first.await.is_err());
        requests.connect(second_id, "sftp://u@h/".to_string());
        assert_eq!(second.await.unwrap(), "sftp://u@h/");
    }

    #[tokio::test]
    async fn a_late_answer_to_a_replaced_request_does_not_end_the_newer_one() {
        let requests = ConnectWindowRequest::new();
        let (first_id, _first) = requests.start();
        let (second_id, mut second) = requests.start();

        requests.connect(first_id, "sftp://old/".to_string());
        assert!(matches!(second.try_recv(), Err(TryRecvError::Empty)));

        requests.connect(second_id, "sftp://u@h/".to_string());
        assert_eq!(second.await.unwrap(), "sftp://u@h/");
    }

    #[tokio::test]
    async fn close_ends_the_current_request_with_nothing() {
        let requests = ConnectWindowRequest::new();
        let (_id, receiver) = requests.start();

        requests.close();

        assert!(receiver.await.is_err());
    }

    #[tokio::test]
    async fn a_request_ends_once() {
        let requests = ConnectWindowRequest::new();
        let (id, receiver) = requests.start();
        requests.connect(id, "smb://server/".to_string());
        requests.close();
        assert_eq!(receiver.await.unwrap(), "smb://server/");

        let (id, mut receiver) = requests.start();
        requests.close();
        requests.connect(id, "smb://server/later".to_string());
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Closed)));
    }
}

#[cfg(all(test, unix))]
mod replace_file_tests {
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_saved_file_is_whole_and_readable_by_its_user_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        super::replace_file(&path, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!dir.path().join("preferences.json.tmp").exists());
    }

    #[test]
    fn a_saved_file_kept_through_a_link_stays_where_the_link_points() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("dotfiles");
        std::fs::create_dir(&kept).unwrap();
        std::fs::write(kept.join("preferences.json"), "old").unwrap();
        let link = dir.path().join("preferences.json");
        std::os::unix::fs::symlink(kept.join("preferences.json"), &link).unwrap();

        super::replace_file(&link, "new").unwrap();

        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(kept.join("preferences.json")).unwrap(),
            "new"
        );
    }
}

#[cfg(test)]
mod dir_prefs_tests {
    use super::{save_dir_prefs, saved_dir_prefs};
    use serde_json::json;

    #[test]
    fn settings_under_another_address_are_found_and_go_over_the_key() {
        let name_only = json!({
            "directoryPreferences": {
                "gdrive://ana@example.com/My Drive/Projects": {"view": "list", "sort": "name"}
            }
        });
        assert_eq!(
            saved_dir_prefs(
                &name_only,
                "gdrive://ana@example.com/id/P",
                &["gdrive://ana@example.com/My Drive/Projects".to_string()],
            ),
            json!({"view": "list", "sort": "name"})
        );

        // A change saved while the folder could not be identified is newer than the fields under its ID.
        let both = json!({
            "directoryPreferences": {
                "name": {"view": "icons"},
                "key": {"view": "list", "sort": "name"}
            }
        });
        assert_eq!(
            saved_dir_prefs(&both, "key", &["name".to_string()]),
            json!({"view": "icons", "sort": "name"})
        );
    }

    #[test]
    fn saving_moves_another_address_into_the_one_entry() {
        let mut v = json!({
            "directoryPreferences": {
                "name": {"view": "list", "sort": "name"},
                "key": {"view": "icons", "width": 1},
                "other": {"view": "columns"}
            }
        });
        save_dir_prefs(
            &mut v,
            "key".to_string(),
            &["name".to_string()],
            json!({"sort": "date", "hidden": false}),
        );
        assert_eq!(
            v,
            json!({
                "directoryPreferences": {
                    "key": {"view": "list", "width": 1, "sort": "date", "hidden": false},
                    "other": {"view": "columns"}
                }
            })
        );
    }

    #[test]
    fn saving_with_no_other_key_merges_and_a_non_object_replaces() {
        let mut v = json!({
            "directoryPreferences": {
                "key": {"view": "list"}
            }
        });
        save_dir_prefs(&mut v, "key".to_string(), &[], json!({"sort": "name"}));
        assert_eq!(
            v["directoryPreferences"]["key"],
            json!({"view": "list", "sort": "name"})
        );

        save_dir_prefs(&mut v, "key".to_string(), &[], json!("replaced"));
        assert_eq!(v["directoryPreferences"]["key"], json!("replaced"));
    }

    #[test]
    fn saving_creates_directory_preferences() {
        let mut v = json!({});
        save_dir_prefs(&mut v, "key".to_string(), &[], json!({"view": "list"}));
        assert_eq!(
            v,
            json!({"directoryPreferences": {"key": {"view": "list"}}})
        );
    }
}

#[cfg(test)]
mod pinned_directory_tests {
    use super::{kept_pins, StoredPinnedDirectory};

    fn pin(name: &str, path: &str) -> StoredPinnedDirectory {
        StoredPinnedDirectory {
            name: name.to_string(),
            path: path.to_string(),
            pinned_at: "2026-01-02T03:04:05Z".parse().unwrap(),
        }
    }

    #[test]
    fn a_folder_pin_drops_a_password_and_sftp_port_22_and_keeps_its_name() {
        let kept = kept_pins(&[
            pin("team", "sftp://alice:secret@host:22/team"),
            pin("share", "smb://alice:secret@nas/share"),
        ]);
        assert_eq!(
            kept,
            vec![
                pin("team", "sftp://alice@host/team"),
                pin("share", "smb://nas/share"),
            ]
        );
    }

    #[test]
    fn a_server_root_drops_a_password_an_smb_user_and_sftp_port_22_from_its_name() {
        assert_eq!(
            kept_pins(&[pin("alice:secret@host:22", "sftp://alice:secret@host:22")]),
            vec![pin("alice@host", "sftp://alice@host")]
        );
        assert_eq!(
            kept_pins(&[pin("alice:secret@nas", "smb://alice:secret@nas")]),
            vec![pin("nas", "smb://nas")]
        );
        assert_eq!(
            kept_pins(&[pin("alice@files.example", "sftp://files.example:22")]),
            vec![pin("alice@files.example", "sftp://files.example")]
        );
        assert_eq!(
            kept_pins(&[pin("alice@host:22", "sftp://alice@host")]),
            vec![pin("alice@host", "sftp://alice@host")]
        );
        assert_eq!(
            kept_pins(&[pin("Work", "sftp://alice@host")]),
            vec![pin("Work", "sftp://alice@host")]
        );
        // A root saved with its trailing `/` is the same root.
        assert_eq!(
            kept_pins(&[
                pin("alice:secret@nas", "smb://alice:secret@nas/"),
                pin("nas", "smb://nas"),
            ]),
            vec![pin("nas", "smb://nas")]
        );
    }

    #[test]
    fn a_drive_root_keeps_its_slash() {
        use super::normalize_trailing_slash;

        assert_eq!(normalize_trailing_slash("C:/"), "C:/");
        assert_eq!(normalize_trailing_slash("C:"), "C:/");
        assert_eq!(normalize_trailing_slash("/"), "/");
        assert_eq!(normalize_trailing_slash("//"), "/");
        assert_eq!(normalize_trailing_slash("C:/Users/"), "C:/Users");
        assert_eq!(
            normalize_trailing_slash("gdrive://ana@example.com/"),
            "gdrive://ana@example.com"
        );
    }

    #[test]
    fn a_pin_that_is_not_a_server_root_keeps_its_name() {
        let pins = vec![
            pin("me@home", "smb://nas/share/me@home"),
            pin("alice:x@example.com", "gdrive://alice@example.com"),
        ];
        assert_eq!(kept_pins(&pins), pins);
    }

    #[test]
    fn a_pin_inside_an_archive_keeps_its_name_and_gets_the_cleaned_address() {
        let dirty = "archive:///?src=smb%3A%2F%2Falice%3Asecret%40nas%2Fshare%2Fa.zip&path=%2Fdocs";
        let kept = kept_pins(&[pin("docs", dirty)]);
        assert_eq!(kept[0].path, crate::locations::kept_address(dirty));
        assert!(!kept[0].path.contains("secret"));
        assert_eq!(kept[0].name, "docs");
    }

    #[test]
    fn a_list_that_is_already_clean_comes_back_equal() {
        let pins = vec![
            pin("Projects", "/Users/a/Projects"),
            pin("Shared", "gdrive://alice@example.com/Shared"),
            pin("team", "sftp://alice@host:2222/team"),
            pin("share", "smb://nas/share"),
            pin("alice@host", "sftp://alice@host"),
        ];
        assert_eq!(kept_pins(&pins), pins);
    }

    #[test]
    fn two_pins_that_become_one_address_keep_only_the_first() {
        // The second pin of each pair has a later time, so the expected pin's time from `pin` shows the first one stayed.
        let later = "2026-06-07T08:09:10Z".parse().unwrap();
        assert_eq!(
            kept_pins(&[
                pin("team", "sftp://alice@host:22/team"),
                StoredPinnedDirectory {
                    pinned_at: later,
                    ..pin("team", "sftp://alice@host/team")
                },
            ]),
            vec![pin("team", "sftp://alice@host/team")]
        );
        assert_eq!(
            kept_pins(&[
                pin("share", "smb://alice@nas/share"),
                StoredPinnedDirectory {
                    pinned_at: later,
                    ..pin("share", "smb://nas/share")
                },
            ]),
            vec![pin("share", "smb://nas/share")]
        );
    }
}

#[cfg(all(test, unix))]
mod local_path_tests {
    #[test]
    fn a_backslash_in_a_nested_name_is_part_of_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let created = super::create_nested_folders(
            dir.path().to_string_lossy().to_string(),
            "ACME\\Proofs/2026".to_string(),
        );

        assert!(created.is_ok());
        assert!(dir.path().join("ACME\\Proofs").join("2026").is_dir());
        assert!(!dir.path().join("ACME").exists());
    }

    #[test]
    fn a_link_out_of_the_base_is_refused_before_anything_is_made() {
        let base = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let year = outside.path().join("2026");
        std::fs::create_dir(&year).unwrap();
        std::fs::write(year.join("keep.txt"), b"keep").unwrap();
        std::os::unix::fs::symlink(outside.path(), base.path().join("Projects")).unwrap();

        let created = super::create_nested_folders(
            base.path().to_string_lossy().to_string(),
            "Projects/2026".to_string(),
        );
        assert!(created.is_err());
        assert!(outside.path().join("2026/keep.txt").exists());

        let created = super::create_nested_folders(
            base.path().to_string_lossy().to_string(),
            "Projects/new".to_string(),
        );
        assert!(created.is_err());
        assert!(!outside.path().join("new").exists());
    }

    #[test]
    fn a_preference_key_keeps_a_backslash() {
        assert_eq!(
            super::normalize_path("/jobs/ACME\\Proofs".to_string()),
            "/jobs/ACME\\Proofs"
        );
        assert_eq!(
            super::normalize_path("/jobs/ACME/Proofs/".to_string()),
            "/jobs/ACME/Proofs"
        );
    }

    #[test]
    fn a_tab_at_the_end_of_a_nested_name_is_refused_before_anything_is_made() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Proofs")).unwrap();

        let created = super::create_nested_folders(
            dir.path().to_string_lossy().to_string(),
            "Proofs\t".to_string(),
        );

        assert!(created.is_err());
        assert!(!dir.path().join("Proofs\t").exists());
    }

    #[test]
    fn a_nested_name_that_ends_in_a_period_or_a_space_is_kept() {
        let dir = tempfile::tempdir().unwrap();

        for name in ["Acme Inc.", "Acme Inc. "] {
            let created = super::create_nested_folders(
                dir.path().to_string_lossy().to_string(),
                name.to_string(),
            );

            assert_eq!(
                created,
                Ok(dir.path().join(name).to_string_lossy().to_string())
            );
        }
    }

    #[test]
    fn a_nested_name_keeps_what_only_windows_refuses() {
        let dir = tempfile::tempdir().unwrap();

        for name in ["Q1: draft", "a|b", "aux"] {
            let created = super::create_nested_folders(
                dir.path().to_string_lossy().to_string(),
                name.to_string(),
            );

            assert_eq!(
                created,
                Ok(dir.path().join(name).to_string_lossy().to_string())
            );
        }
    }

    #[test]
    fn a_conflict_rename_is_used_as_typed_or_refused() {
        assert_eq!(
            super::checked_conflict_name("ACME\\Proofs (2)"),
            Ok("ACME\\Proofs (2)".to_string())
        );
        assert!(super::checked_conflict_name("jobs/proof.pdf").is_err());
        assert!(super::checked_conflict_name("ACME\tProofs.pdf").is_err());
        for name in ["", ".", ".."] {
            assert!(super::checked_conflict_name(name).is_err());
        }
    }

    #[test]
    fn a_share_key_keeps_its_leading_slashes() {
        assert_eq!(
            super::normalize_path("//fileserver/artwork/".to_string()),
            "//fileserver/artwork"
        );
        assert_eq!(
            super::normalize_path("///fileserver//artwork".to_string()),
            "//fileserver/artwork"
        );
    }

    #[test]
    fn a_nested_name_keeps_a_final_space() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Proofs")).unwrap();
        std::fs::create_dir(dir.path().join("Proofs ")).unwrap();

        let created = super::create_nested_folders(
            dir.path().to_string_lossy().to_string(),
            "Proofs ".to_string(),
        );

        assert_eq!(
            created,
            Ok(dir.path().join("Proofs ").to_string_lossy().to_string())
        );
    }
}
