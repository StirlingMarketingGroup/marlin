//! The mount commands, and the request that stops the mount helper when the user quits.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::path::{Component, Path};

use marlin_mount_client::protocol::{
    methods, AccountParams, DeadMount, Identified, IdentifyParams, LocateParams, MountParams,
    MountState, MountStatus, UnsentFiles, UnsentParams,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tauri::AppHandle;

/// What the app knows about the helper's mounts: the latest status of each, from the helper's answers and its `mountChanged` notifications.
static MOUNTS: std::sync::Mutex<MountTable> = std::sync::Mutex::new(MountTable::new());

/// The latest status of each mount, one per provider and account.
///
/// The helper writes an answer and a notification from separate tasks, and a command reads its answer while the client's reader goes on with notifications. So an answer can land after a notification that is newer than it. Notifications arrive in the order the changes happened, so an answer changes a mount only when no notification about that mount arrived after the request was sent. A mount the helper no longer has stays as `unmounted`, so an older answer cannot bring it back.
struct MountTable {
    /// How many notifications have arrived. A request takes this number before it is sent.
    notices: u64,
    mounts: BTreeMap<MountKey, Known>,
}

/// What names one mount: its provider and its account.
type MountKey = (String, String);

/// One mount's latest status, and the number of the last notification about it, 0 when none came.
struct Known {
    status: MountStatus,
    notified: u64,
}

impl MountTable {
    const fn new() -> Self {
        Self {
            notices: 0,
            mounts: BTreeMap::new(),
        }
    }

    /// The number a request takes before it is sent, for [`Self::answered`].
    fn asked(&self) -> u64 {
        self.notices
    }

    /// A `mountChanged`. It is always the newest word on its mount.
    #[cfg(unix)]
    fn changed(&mut self, status: &MountStatus) {
        self.notices += 1;
        let key = (status.provider.clone(), status.account.clone());
        let known = Known {
            status: status.clone(),
            notified: self.notices,
        };
        self.mounts.insert(key, known);
    }

    /// An answer about one mount, to a request that took `asked`: its status, or `None` when the helper has no such mount, which marks a known mount `unmounted`. Ignored when a notification about the mount came after `asked`.
    fn answered(&mut self, asked: u64, key: MountKey, status: Option<&MountStatus>) {
        match (self.mounts.entry(key), status) {
            (Entry::Occupied(known), _) if known.get().notified > asked => {}
            (Entry::Occupied(mut known), Some(status)) => known.get_mut().status = status.clone(),
            (Entry::Occupied(mut known), None) => {
                known.get_mut().status.state = MountState::Unmounted;
            }
            (Entry::Vacant(slot), Some(status)) => {
                slot.insert(Known {
                    status: status.clone(),
                    notified: 0,
                });
            }
            (Entry::Vacant(_), None) => {}
        }
    }

    /// A `list` answer, to a request that took `asked`: every mount the helper has. Each listed mount is an answer about it, and each known mount the list leaves out is an answer of `None`.
    fn listed(&mut self, asked: u64, statuses: &[MountStatus]) {
        let listed: BTreeMap<MountKey, &MountStatus> = statuses
            .iter()
            .map(|status| ((status.provider.clone(), status.account.clone()), status))
            .collect();
        let left_out: Vec<MountKey> = self
            .mounts
            .keys()
            .filter(|key| !listed.contains_key(*key))
            .cloned()
            .collect();
        for key in left_out {
            self.answered(asked, key, None);
        }
        for (key, status) in listed {
            self.answered(asked, key, Some(status));
        }
    }

    /// The connection to the helper ended, so the app knows nothing about the mounts.
    #[cfg(unix)]
    fn clear(&mut self) {
        self.mounts.clear();
    }

    /// The status the app holds for this mount, in any state. A mount it saw go away since the helper started stays as `unmounted`: an eject in Marlin, in Finder or a file manager, or in another Marlin.
    fn known(&self, provider: &str, account: &str) -> Option<MountStatus> {
        self.mounts
            .get(&(provider.to_owned(), account.to_owned()))
            .map(|known| known.status.clone())
    }

    /// Forgets this mount, as if the app never saw it.
    fn forget(&mut self, provider: &str, account: &str) {
        self.mounts
            .remove(&(provider.to_owned(), account.to_owned()));
    }

    /// The mount that holds `path`, and the path inside it with `/` between names. Only a mount that is up holds a path. The path is compared as given, with no disk access: a path with a `..` in it is in no mount, because it can lead out of one. A link in the path is not followed.
    fn holding(&self, path: &Path) -> Option<MountedPath> {
        if path.components().any(|name| name == Component::ParentDir) {
            return None;
        }
        // Mount points are folders side by side in the mount folder, so at most one holds a path.
        self.mounts
            .values()
            .filter(|known| known.status.state.is_up())
            .find_map(|known| {
                // Whole names are compared, so `gdrive-ana` never holds `gdrive-ana2/x`.
                let inside = path.strip_prefix(&known.status.mount_point).ok()?;
                // Names in a mount come from the remote, as UTF-8.
                let names: Option<Vec<&str>> = inside
                    .components()
                    .map(|name| name.as_os_str().to_str())
                    .collect();
                Some(MountedPath {
                    mount: known.status.clone(),
                    path: names?.join("/"),
                })
            })
    }

    /// The status of the mount of `provider` and `account` while it is up.
    fn up(&self, provider: &str, account: &str) -> Option<MountStatus> {
        self.mounts
            .get(&(provider.to_owned(), account.to_owned()))
            .filter(|known| known.status.state.is_up())
            .map(|known| known.status.clone())
    }

    /// Whether any mount is up.
    fn any_up(&self) -> bool {
        self.mounts.values().any(|known| known.status.state.is_up())
    }
}

/// A path in a mount: the mount, and the path inside it.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedPath {
    pub(crate) mount: MountStatus,
    pub(crate) path: String,
}

/// Why a mount command failed. `code` is the helper's own error code, and is missing when the failure was not an answer from the helper.
#[derive(Debug, Serialize)]
pub struct MountCommandError {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) code: Option<i32>,
    message: String,
}

impl MountCommandError {
    fn message(message: impl ToString) -> Self {
        Self {
            code: None,
            message: message.to_string(),
        }
    }
}

/// A helper error as a mount command's failure. An answer from the helper keeps its code.
#[cfg(unix)]
fn answer_error(error: marlin_mount_client::ClientError) -> MountCommandError {
    use marlin_mount_client::ClientError;

    match error {
        ClientError::Rpc(error) => MountCommandError {
            code: Some(error.code),
            message: error.message,
        },
        error => MountCommandError::message(error),
    }
}

/// The app's one connection to the helper.
#[cfg(unix)]
static CLIENT: tokio::sync::Mutex<Option<std::sync::Arc<marlin_mount_client::Client>>> =
    tokio::sync::Mutex::const_new(None);

/// The connection to the helper while it is open. It never starts a helper.
#[cfg(unix)]
async fn open_client() -> Option<std::sync::Arc<marlin_mount_client::Client>> {
    let slot = CLIENT.lock().await;
    slot.as_ref().filter(|client| !client.is_closed()).cloned()
}

/// Sends one request to the helper. Connects first when there is no open connection, which starts the helper when none is running.
#[cfg(unix)]
async fn call<T: DeserializeOwned>(
    app: &AppHandle,
    method: &str,
    params: impl Serialize,
) -> Result<T, MountCommandError> {
    use std::sync::Arc;

    use marlin_mount_client::{Client, Event, Start};
    use tauri::{Emitter, Manager};

    let client = {
        // Held across the connect, so two commands at once start one helper. Released before the request, which can take long.
        let mut slot = CLIENT.lock().await;
        match slot.as_ref().filter(|client| !client.is_closed()) {
            Some(client) => Arc::clone(client),
            None => {
                let start = Start {
                    // The one place a helper is looked for: beside the app binary. That covers a dev build and a bundle. `PATH` is never searched.
                    binary: std::env::current_exe()
                        .map_err(MountCommandError::message)?
                        .with_file_name("marlin-mount"),
                    socket: marlin_mount_client::default_socket().ok_or_else(|| {
                        MountCommandError::message(
                            "Could not find a folder for the mount helper's socket.",
                        )
                    })?,
                    root: None,
                    mount_points: None,
                    log: app
                        .path()
                        .app_log_dir()
                        .map_err(MountCommandError::message)?
                        .join("marlin-mount.log"),
                };
                let app = app.clone();
                let client = Client::connect(&start, move |event| match event {
                    Event::Changed(status) => {
                        MOUNTS.lock().unwrap().changed(&status);
                        let _ = app.emit("mount-changed", status);
                    }
                    Event::Unsent(files) => {
                        let _ = app.emit("unsent-changed", files);
                    }
                    Event::Closed => {
                        MOUNTS.lock().unwrap().clear();
                        let _ = app.emit("mount-helper-closed", ());
                    }
                })
                .await
                .map_err(MountCommandError::message)?;
                // So the table holds every mount from the moment the app connects, whatever the frontend asks first.
                let asked = MOUNTS.lock().unwrap().asked();
                let statuses: Vec<MountStatus> = client
                    .call(methods::LIST, ())
                    .await
                    .map_err(MountCommandError::message)?;
                MOUNTS.lock().unwrap().listed(asked, &statuses);
                let client = Arc::new(client);
                *slot = Some(Arc::clone(&client));
                client
            }
        }
    };
    client.call(method, params).await.map_err(answer_error)
}

#[cfg(not(unix))]
async fn call<T: DeserializeOwned>(
    _app: &AppHandle,
    _method: &str,
    _params: impl Serialize,
) -> Result<T, MountCommandError> {
    Err(MountCommandError::message(
        "Marlin cannot mount on this OS yet.",
    ))
}

#[tauri::command]
pub async fn list_mounts(app: AppHandle) -> Result<Vec<MountStatus>, MountCommandError> {
    let asked = MOUNTS.lock().unwrap().asked();
    let statuses: Vec<MountStatus> = call(&app, methods::LIST, ()).await?;
    MOUNTS.lock().unwrap().listed(asked, &statuses);
    Ok(statuses)
}

#[tauri::command]
pub async fn get_mount_status(
    app: AppHandle,
    provider: String,
    account: String,
) -> Result<Option<MountStatus>, MountCommandError> {
    let asked = MOUNTS.lock().unwrap().asked();
    let params = AccountParams {
        provider: provider.clone(),
        account: account.clone(),
    };
    let status: Option<MountStatus> = call(&app, methods::STATUS, params).await?;
    MOUNTS
        .lock()
        .unwrap()
        .answered(asked, (provider, account), status.as_ref());
    Ok(status)
}

/// Forgets an account's mount, so an account removed and added again mounts by itself.
pub fn forget_mount(provider: &str, account: &str) {
    MOUNTS.lock().unwrap().forget(provider, account);
}

/// Mounts one account. `automatic` is true when the window mounts a saved account by itself; such a mount answers the status the app holds when it holds one, and mounts only an account it does not hold. A mount the user asks for always goes ahead.
#[tauri::command]
pub async fn mount_account(
    app: AppHandle,
    provider: String,
    account: String,
    name: String,
    automatic: bool,
) -> Result<MountStatus, MountCommandError> {
    if automatic {
        if let Some(status) = MOUNTS.lock().unwrap().known(&provider, &account) {
            // The app already holds this mount: one that went away or failed waits for the user, or for a new helper or the next launch (decision 0009, choice 4).
            return Ok(status);
        }
    }
    let asked = MOUNTS.lock().unwrap().asked();
    let params = MountParams {
        provider: provider.clone(),
        account: account.clone(),
        name,
    };
    let status = call(&app, methods::MOUNT, params).await?;
    MOUNTS
        .lock()
        .unwrap()
        .answered(asked, (provider, account), Some(&status));
    Ok(status)
}

#[tauri::command]
pub async fn unmount_account(
    app: AppHandle,
    provider: String,
    account: String,
) -> Result<(), MountCommandError> {
    call(&app, methods::UNMOUNT, AccountParams { provider, account }).await
}

#[tauri::command]
pub async fn list_dead_mounts(app: AppHandle) -> Result<Vec<DeadMount>, MountCommandError> {
    call(&app, methods::DEAD_MOUNTS, ()).await
}

#[tauri::command]
pub async fn list_unsent_files(
    app: AppHandle,
    provider: String,
    account: String,
) -> Result<Option<UnsentFiles>, MountCommandError> {
    call(&app, methods::UNSENT, AccountParams { provider, account }).await
}

#[tauri::command]
pub async fn retry_unsent_file(
    app: AppHandle,
    provider: String,
    account: String,
    mount_id: String,
    node: u64,
) -> Result<(), MountCommandError> {
    let params = UnsentParams {
        provider,
        account,
        mount_id,
        node,
    };
    call(&app, methods::RETRY_UNSENT, params).await
}

#[tauri::command]
pub async fn discard_unsent_file(
    app: AppHandle,
    provider: String,
    account: String,
    mount_id: String,
    node: u64,
) -> Result<(), MountCommandError> {
    let params = UnsentParams {
        provider,
        account,
        mount_id,
        node,
    };
    call(&app, methods::DISCARD_UNSENT, params).await
}

#[tauri::command]
pub async fn locate_in_mount(
    app: AppHandle,
    provider: String,
    account: String,
    reference: String,
) -> Result<Option<String>, MountCommandError> {
    let params = LocateParams {
        provider,
        account,
        reference,
    };
    call(&app, methods::LOCATE, params).await
}

#[tauri::command]
pub async fn identify_in_mount(
    app: AppHandle,
    provider: String,
    account: String,
    path: String,
) -> Result<Identified, MountCommandError> {
    let params = IdentifyParams {
        provider,
        account,
        path,
    };
    call(&app, methods::IDENTIFY, params).await
}

#[tauri::command]
pub async fn refresh_mount(
    app: AppHandle,
    provider: String,
    account: String,
) -> Result<(), MountCommandError> {
    call(&app, methods::REFRESH, AccountParams { provider, account }).await
}

/// A picture of a file in a mount that the mount's remote made. It lives in a private temp folder of the app's own, which goes when this is dropped.
#[cfg(unix)]
pub(crate) struct RemotePicture {
    /// Removes the folder and the picture when dropped.
    _folder: tempfile::TempDir,
    pub(crate) file: std::path::PathBuf,
    /// The file's own width and height, when the remote knows them.
    pub(crate) dimensions: Option<marlin_mount_client::protocol::Dimensions>,
}

/// Google Drive's own picture of the file at `path`, when `path` is in a Google Drive mount that is up and Drive has the file's current bytes. `None` sends the caller to the file itself. It reads the mount table and uses the open connection only, so it never starts a helper and never waits for one to connect.
#[cfg(unix)]
pub(crate) async fn remote_thumbnail(path: &Path, size: u32) -> Option<RemotePicture> {
    use std::os::unix::fs::PermissionsExt;

    use marlin_mount_client::protocol::{ThumbnailParams, Thumbnailed};

    let mounted = MOUNTS.lock().unwrap().holding(path)?;
    // Only the Drive provider makes pictures. Asking another mount would walk its folders for nothing.
    if mounted.mount.provider != "gdrive" {
        return None;
    }
    // The table holds a mount only while a connection is open, or at the end of a connect, which keeps this lock until it has listed the mounts. So this never waits for a helper to start.
    let client = open_client().await?;
    // The folder is the app's own, and only this user may list it. A cancelled thumbnail drops it before the helper answers, and a helper that writes later finds no folder and leaves nothing behind.
    let folder = tempfile::Builder::new()
        .prefix("marlin-thumbnail-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .ok()?;
    let file = folder.path().join("picture");
    let params = ThumbnailParams {
        provider: mounted.mount.provider,
        account: mounted.mount.account,
        path: mounted.path,
        size,
        file: file.to_str()?.to_owned(),
    };
    match client.call(methods::THUMBNAIL, params).await {
        Ok(Thumbnailed::Written { dimensions }) => Some(RemotePicture {
            _folder: folder,
            file,
            dimensions,
        }),
        Ok(answer) => {
            log::debug!("The mount helper gave no picture of the file: {answer:?}");
            None
        }
        Err(error) => {
            log::debug!("The mount helper gave no picture of the file: {error}");
            None
        }
    }
}

/// Reads the app's mount table only, so it never starts a helper. The table is empty until the first command that sends a request, so call `list_mounts` first at launch.
#[tauri::command]
pub fn find_mount(path: String) -> Option<MountedPath> {
    MOUNTS.lock().unwrap().holding(Path::new(&path))
}

/// The mount of `provider` and `account` when the app's mount table holds it up. It reads the table only, so it never starts a helper, and it answers `None` before the first command that sends the helper a request.
pub(crate) fn mount_up(provider: &str, account: &str) -> Option<MountStatus> {
    MOUNTS.lock().unwrap().up(provider, account)
}

/// Sends one request over the open connection. It never starts a helper, so ask only about a mount the table holds up: the table holds a mount only while a connection is open.
#[cfg(unix)]
pub(crate) async fn ask<T: DeserializeOwned>(
    method: &str,
    params: impl Serialize,
) -> Result<T, MountCommandError> {
    let client = open_client()
        .await
        .ok_or_else(|| MountCommandError::message(marlin_mount_client::ClientError::Closed))?;
    client.call(method, params).await.map_err(answer_error)
}

/// Sends one request over the open connection. This OS has no mount helper.
#[cfg(not(unix))]
pub(crate) async fn ask<T: DeserializeOwned>(
    _method: &str,
    _params: impl Serialize,
) -> Result<T, MountCommandError> {
    Err(MountCommandError::message(
        "Marlin cannot mount on this OS yet.",
    ))
}

/// The mount that holds `path`, as `MountTable::holding` gives it. When the path as given is in no mount, the folder that holds it is resolved on the disk and tried again, so a link on the way to a mount still finds it. The item itself is never followed. It never asks the helper.
pub(crate) fn holding_on_disk(path: &Path) -> Option<MountedPath> {
    {
        let table = MOUNTS.lock().unwrap();
        if let Some(mounted) = table.holding(path) {
            return Some(mounted);
        }
        // With no mount up, nothing on the disk can lead into one, so a path on a slow disk is never touched for nothing.
        if !table.any_up() {
            return None;
        }
    }
    // The table's lock is dropped before this: `canonicalize` can touch a mount.
    let real = std::fs::canonicalize(path.parent()?)
        .ok()?
        .join(path.file_name()?);
    MOUNTS.lock().unwrap().holding(&real)
}

/// What became of a copy that the paste asked the helper for.
#[cfg(unix)]
pub(crate) enum MountCopy {
    /// The remote made the copy, and the mount shows it at this path: `to`'s folder, as the caller named it, and the name the mount gave the copy.
    Copied(std::path::PathBuf),
    /// The two paths are not in one mount that is up, or the copy may not use the remote's copy (decision 0009, choice 7). Nothing changed, so the caller copies through the filesystem.
    NotEligible,
    /// The copy failed, and nothing at `to` is the caller's to remove: the helper removed the items it knows the copy made (#795), or no answer came and the copy may still be running.
    Failed(String),
    /// The copy failed, and the helper could not remove everything the copy made.
    PartialCopyLeft(String),
}

/// Copies `from` to the free path `to` with the remote's own copy when the mount table puts both in one mount that is up, so no bytes pass through this computer and a Google Doc's copy is a Google Doc (#682). Like `remote_thumbnail` it uses the open connection only and never starts a helper. It blocks until the helper answers, so call it on a blocking thread.
#[cfg(unix)]
pub(crate) fn copy_in_mount(from: &Path, to: &Path) -> MountCopy {
    use marlin_mount_client::protocol::{error_codes, Copied, CopyParams};
    use marlin_mount_client::ClientError;

    let Some(from_mounted) = holding_on_disk(from) else {
        return MountCopy::NotEligible;
    };
    let Some(to_mounted) = holding_on_disk(to) else {
        return MountCopy::NotEligible;
    };
    if from_mounted.mount.provider != to_mounted.mount.provider
        || from_mounted.mount.account != to_mounted.mount.account
    {
        return MountCopy::NotEligible;
    }

    // Both paths are in one mount, so only the helper may decide that the item copies through the filesystem. A silent filesystem copy would turn a Google Doc into a web page.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return MountCopy::Failed("Marlin could not reach the mount helper to copy.".to_string());
    };
    let params = CopyParams {
        provider: from_mounted.mount.provider,
        account: from_mounted.mount.account,
        from: from_mounted.path,
        to: to_mounted.path,
    };
    runtime.block_on(async move {
        let Some(client) = open_client().await else {
            return MountCopy::Failed(ClientError::Closed.to_string());
        };
        match client.call::<Copied>(methods::COPY, params).await {
            // The folder stays as the caller named it, which may be through a link, so the window finds the copy where it looks.
            Ok(Copied::Copied { path }) => {
                MountCopy::Copied(to.with_file_name(path.rsplit('/').next().unwrap_or(&path)))
            }
            Ok(Copied::NotEligible) => MountCopy::NotEligible,
            Err(ClientError::Rpc(error)) if error.code == error_codes::PARTIAL_COPY_LEFT => {
                MountCopy::PartialCopyLeft(error.message)
            }
            // A copy goes on when its connection closes, and removes what it made itself if it fails.
            Err(error) => MountCopy::Failed(error.to_string()),
        }
    })
}

/// Asks the helper to unmount everything and exit. Never starts one.
///
/// It returns once the request is sent. The helper then finishes its uploads and unmounts even when the app has gone, so a quit never waits for an upload.
pub fn stop_at_quit() {
    #[cfg(unix)]
    if let Some(socket) = marlin_mount_client::default_socket() {
        stop(&socket);
    }
}

/// `stop_at_quit` for the helper on `socket`. Apart so that a test can name a socket of its own.
#[cfg(unix)]
fn stop(socket: &std::path::Path) {
    // The timer is made inside `block_on`: it needs the runtime, and this runs on the main thread, outside it.
    let sent = tauri::async_runtime::block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            marlin_mount_client::ask_to_stop(socket),
        )
        .await
    });
    match sent {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => log::warn!("The mount helper could not be stopped: {error}"),
        Err(_) => log::warn!("The mount helper did not take the request to stop in time."),
    }
}

#[cfg(all(test, unix))]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};

    use marlin_mount_client::protocol::{MountState, MountStatus};

    /// Every test that changes `MOUNTS` or `CLIENT` holds it for its whole run, because `Reset` clears both and tests run on parallel threads.
    pub(crate) static GLOBALS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Clears the mount table and the helper connection when a test that changed them ends.
    pub(crate) struct Reset;

    impl Drop for Reset {
        fn drop(&mut self) {
            if let Ok(mut client) = super::CLIENT.try_lock() {
                *client = None;
            }
            super::MOUNTS.lock().unwrap().clear();
        }
    }

    /// Puts a mount that is up in the app's mount table, as a `mountChanged` would.
    pub(crate) fn mounted(provider: &str, account: &str, mount_point: &Path) {
        super::MOUNTS.lock().unwrap().changed(&MountStatus {
            provider: provider.to_string(),
            account: account.to_string(),
            name: mount_point
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string(),
            mount_point: mount_point.to_str().unwrap().to_string(),
            state: MountState::Mounted,
            error: None,
            read_only: None,
        });
    }

    /// Puts `status` in the app's mount table, as a `mountChanged` would, in whatever state it names.
    pub(crate) fn status_changed(status: &MountStatus) {
        super::MOUNTS.lock().unwrap().changed(status);
    }

    /// A fake helper's answer to one request: `{"result": ...}` or `{"error": {"code", "message"}}`.
    pub(crate) type Answer =
        std::pin::Pin<Box<dyn std::future::Future<Output = serde_json::Value> + Send>>;

    /// Serves a fake helper on `socket` and makes it the app's connection. `hello` gets this protocol's number. Every other request is kept in the returned list and gets `answer(params)`.
    pub(crate) async fn connect_fake_helper(
        socket: PathBuf,
        answer: impl Fn(serde_json::Value) -> Answer + Send + 'static,
    ) -> std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>> {
        use std::sync::{Arc, Mutex};

        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        use tokio::net::UnixListener;

        let listener = UnixListener::bind(&socket).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asked_for_task = Arc::clone(&asked);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut writer) = stream.into_split();
            let mut lines = tokio::io::BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let mut response = if request["method"] == "hello" {
                    serde_json::json!({
                        "result": {
                            "protocol": marlin_mount_client::protocol::PROTOCOL_VERSION,
                            "version": "fake",
                        }
                    })
                } else {
                    asked_for_task.lock().unwrap().push(request.clone());
                    answer(request["params"].clone()).await
                };
                response["jsonrpc"] = serde_json::json!("2.0");
                response["id"] = request["id"].clone();
                writer
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });

        let beside = socket.parent().unwrap().to_path_buf();
        let client = marlin_mount_client::Client::connect(
            &marlin_mount_client::Start {
                binary: beside.join("none"),
                socket,
                root: None,
                mount_points: None,
                log: beside.join("log"),
            },
            |_| {},
        )
        .await
        .unwrap();
        *super::CLIENT.lock().await = Some(Arc::new(client));
        asked
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use marlin_mount_client::protocol::{MountState, MountStatus};

    use super::MountTable;

    #[test]
    fn stopping_at_quit_works_outside_the_runtime_and_with_no_helper() {
        let dir = tempfile::tempdir().unwrap();
        super::stop(&dir.path().join("mount.sock"));
    }

    fn status(account: &str, mount_point: &str, state: MountState) -> MountStatus {
        MountStatus {
            provider: "gdrive".into(),
            account: account.into(),
            name: Path::new(mount_point)
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string(),
            mount_point: mount_point.into(),
            state,
            error: None,
            read_only: None,
        }
    }

    #[test]
    fn holding_finds_a_path_inside_a_mount_that_is_up() {
        let mut table = MountTable::new();
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Mounted));
        let deep = table
            .holding(Path::new("/m/gdrive-ana/My Drive/Projects"))
            .unwrap();
        assert_eq!(deep.path, "My Drive/Projects");
        assert_eq!(deep.mount.account, "ana");
        assert_eq!(table.holding(Path::new("/m/gdrive-ana")).unwrap().path, "");
        assert!(table.holding(Path::new("/m/gdrive-ana2/x")).is_none());
        assert!(table.holding(Path::new("/m/gdrive-ana/../local")).is_none());
        assert_eq!(
            table.holding(Path::new("/m/gdrive-ana/./a/")).unwrap().path,
            "a"
        );
    }

    #[test]
    fn holding_skips_a_mount_that_is_not_up() {
        let mut table = MountTable::new();
        table.changed(&status("start", "/m/gdrive-start", MountState::Starting));
        table.changed(&status("fail", "/m/gdrive-fail", MountState::Failed));
        table.changed(&status("gone", "/m/gdrive-gone", MountState::Unmounted));
        table.changed(&status("off", "/m/gdrive-off", MountState::Offline));
        assert!(table.holding(Path::new("/m/gdrive-start/a")).is_none());
        assert!(table.holding(Path::new("/m/gdrive-fail/a")).is_none());
        assert!(table.holding(Path::new("/m/gdrive-gone/a")).is_none());
        let held = table.holding(Path::new("/m/gdrive-off/a")).unwrap();
        assert_eq!(held.path, "a");
        assert_eq!(held.mount.state, MountState::Offline);
    }

    #[test]
    fn known_is_the_status_the_app_holds() {
        let mut table = MountTable::new();
        assert!(table.known("gdrive", "unknown").is_none());

        table.changed(&status("ana", "/m/gdrive-ana", MountState::Mounted));
        assert_eq!(
            table.known("gdrive", "ana").unwrap().state,
            MountState::Mounted
        );
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Unmounted));
        assert_eq!(
            table.known("gdrive", "ana").unwrap().state,
            MountState::Unmounted
        );

        table.changed(&status("ben", "/m/gdrive-ben", MountState::Mounted));
        let asked = table.asked();
        table.listed(asked, &[]);
        assert_eq!(
            table.known("gdrive", "ben").unwrap().state,
            MountState::Unmounted
        );

        table.forget("gdrive", "ana");
        assert!(table.known("gdrive", "ana").is_none());
    }

    #[test]
    fn a_list_asked_before_an_unmount_does_not_bring_the_mount_back() {
        let mut table = MountTable::new();
        let up = status("ana", "/m/gdrive-ana", MountState::Mounted);
        table.changed(&up);
        let asked = table.asked();
        let mut gone = up.clone();
        gone.state = MountState::Unmounted;
        table.changed(&gone);
        table.listed(asked, &[up]);
        assert!(table.holding(Path::new("/m/gdrive-ana/a")).is_none());
    }

    #[test]
    fn a_status_asked_before_a_newer_change_does_not_replace_it() {
        let mut table = MountTable::new();
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Starting));
        let asked = table.asked();
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Mounted));
        table.answered(
            asked,
            ("gdrive".into(), "ana".into()),
            Some(&status("ana", "/m/gdrive-ana", MountState::Failed)),
        );
        assert_eq!(
            table
                .holding(Path::new("/m/gdrive-ana"))
                .unwrap()
                .mount
                .state,
            MountState::Mounted
        );
        let asked = table.asked();
        table.answered(
            asked,
            ("gdrive".into(), "ana".into()),
            Some(&status("ana", "/m/gdrive-ana", MountState::Offline)),
        );
        assert_eq!(
            table
                .holding(Path::new("/m/gdrive-ana"))
                .unwrap()
                .mount
                .state,
            MountState::Offline
        );
    }

    #[test]
    fn a_list_marks_a_missing_mount_gone_unless_it_started_later() {
        let mut table = MountTable::new();
        table.answered(
            0,
            ("gdrive".into(), "ana".into()),
            Some(&status("ana", "/m/gdrive-ana", MountState::Mounted)),
        );
        let asked = table.asked();
        table.changed(&status("ben", "/m/gdrive-ben", MountState::Mounted));
        table.listed(asked, &[]);
        assert!(table.holding(Path::new("/m/gdrive-ana/a")).is_none());
        assert_eq!(
            table.holding(Path::new("/m/gdrive-ben/a")).unwrap().path,
            "a"
        );
    }

    #[test]
    fn clear_empties_the_table() {
        let mut table = MountTable::new();
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Mounted));
        table.clear();
        assert!(table.holding(Path::new("/m/gdrive-ana")).is_none());
        table.changed(&status("ana", "/m/gdrive-ana", MountState::Degraded));
        assert_eq!(
            table
                .holding(Path::new("/m/gdrive-ana"))
                .unwrap()
                .mount
                .state,
            MountState::Degraded
        );
    }

    fn write_png(path: &Path, width: u32, height: u32) {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
        image
            .save_with_format(path, image::ImageFormat::Png)
            .unwrap();
    }

    fn request(path: &Path) -> crate::thumbnails::ThumbnailRequest {
        use crate::thumbnails::{
            ThumbnailFormat, ThumbnailPriority, ThumbnailQuality, ThumbnailRequest,
        };
        ThumbnailRequest {
            id: "t".into(),
            path: path.to_str().unwrap().to_string(),
            size: 64,
            quality: ThumbnailQuality::Low,
            priority: ThumbnailPriority::High,
            format: ThumbnailFormat::PNG,
            accent: None,
        }
    }

    #[tokio::test]
    async fn a_file_in_a_drive_mount_gets_drives_picture_or_its_own_thumbnail() {
        let _globals = super::testing::GLOBALS.lock().await;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        use tokio::net::UnixListener;

        use crate::thumbnails::generators::{Source, ThumbnailGenerator};
        use crate::thumbnails::{ThumbnailFormat, ThumbnailRequest};

        let within = std::time::Duration::from_secs(10);

        let _reset = super::testing::Reset;
        let dir = tempfile::tempdir().unwrap();
        let mnt = dir.path().join("mnt");
        let drive = mnt.join("My Drive");
        std::fs::create_dir_all(&drive).unwrap();
        // `a.png` has no file, so only Drive's picture can make its thumbnail.
        for name in ["b.png", "c.png", "d.png", "e.png"] {
            write_png(&drive.join(name), 20, 10);
        }
        let outside = dir.path().join("out.png");
        write_png(&outside, 20, 10);
        let sftp = dir.path().join("sftp");
        std::fs::create_dir_all(&sftp).unwrap();
        write_png(&sftp.join("x.png"), 20, 10);

        for (provider, mount_point) in [("gdrive", &mnt), ("sftp", &sftp)] {
            super::MOUNTS.lock().unwrap().changed(&MountStatus {
                provider: provider.into(),
                account: "ana@example.com".into(),
                name: format!("{provider}-ana"),
                mount_point: mount_point.to_str().unwrap().to_string(),
                state: MountState::Mounted,
                error: None,
                read_only: None,
            });
        }

        let socket = dir.path().join("h.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        // Every `thumbnail` request's params, for the checks at the end.
        let asked = Arc::new(Mutex::new(Vec::new()));
        // For `e.png` the fake hands the test its file, waits for the go, then tries to make the file.
        let (held_tx, held_rx) = tokio::sync::oneshot::channel::<std::path::PathBuf>();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let (made_tx, made_rx) = tokio::sync::oneshot::channel::<bool>();
        let written = serde_json::json!({"thumbnail": "written", "dimensions": {"width": 4000, "height": 2000}});
        let fake_asked = Arc::clone(&asked);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut writer) = stream.into_split();
            let mut lines = tokio::io::BufReader::new(read).lines();
            let mut held = Some((held_tx, go_rx, made_tx));
            while let Ok(Some(line)) = lines.next_line().await {
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let params = &request["params"];
                let file = params["file"].as_str().unwrap_or_default().to_string();
                let result = if request["method"] == "hello" {
                    serde_json::json!({
                        "protocol": marlin_mount_client::protocol::PROTOCOL_VERSION,
                        "version": "fake",
                    })
                } else {
                    fake_asked.lock().unwrap().push(request.clone());
                    match params["path"].as_str().unwrap_or_default() {
                        "My Drive/a.png" | "My Drive/f.jpg" => {
                            write_png(Path::new(&file), 40, 20);
                            written.clone()
                        }
                        "My Drive/c.png" => serde_json::json!({"thumbnail": "not-eligible"}),
                        "My Drive/d.png" => {
                            std::fs::write(&file, b"not an image").unwrap();
                            written.clone()
                        }
                        "My Drive/e.png" => {
                            let (held_tx, go_rx, made_tx) = held.take().unwrap();
                            held_tx.send(file.clone().into()).unwrap();
                            go_rx.await.unwrap();
                            made_tx.send(std::fs::File::create(&file).is_ok()).unwrap();
                            serde_json::json!({"thumbnail": "no-picture"})
                        }
                        _ => serde_json::json!({"thumbnail": "no-picture"}),
                    }
                };
                let answer =
                    serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
                writer
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });

        let client = marlin_mount_client::Client::connect(
            &marlin_mount_client::Start {
                binary: dir.path().join("none"),
                socket,
                root: None,
                mount_points: None,
                log: dir.path().join("log"),
            },
            |_| {},
        )
        .await
        .unwrap();
        *super::CLIENT.lock().await = Some(Arc::new(client));

        let a = drive.join("a.png");
        // A command that holds the connection for a moment only delays Drive's picture.
        let held = super::CLIENT.lock().await;
        let asking = tokio::spawn(ThumbnailGenerator::prepare(request(&a)));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(held);
        let prepared = tokio::time::timeout(within, asking)
            .await
            .expect("the a.png thumbnail never finished")
            .unwrap()
            .unwrap();
        assert_eq!(prepared.request.path, a.to_str().unwrap());
        let Source::RemotePicture(picture) = &prepared.source else {
            panic!("a.png got no picture from the helper");
        };
        let folder = picture.file.parent().unwrap().to_path_buf();
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let made = ThumbnailGenerator::generate(&prepared).unwrap();
        assert_eq!(
            (made.image_width, made.image_height),
            (Some(4000), Some(2000))
        );
        drop(prepared);
        assert!(!folder.exists());

        // A WebP request takes the format of the file's own extension: Drive's PNG picture of a JPEG photo stays JPEG.
        let f = drive.join("f.jpg");
        let webp = ThumbnailRequest {
            format: ThumbnailFormat::WebP,
            ..request(&f)
        };
        let prepared = ThumbnailGenerator::prepare(webp).await.unwrap();
        let made = ThumbnailGenerator::generate(&prepared).unwrap();
        assert!(made.data_url.starts_with("data:image/jpeg"));

        // No picture, unsent bytes, a picture that does not decode, a mount that is not Google Drive's, and a path in no mount: the file makes the thumbnail.
        let sftp_file = sftp.join("x.png");
        for path in [
            drive.join("b.png"),
            drive.join("c.png"),
            drive.join("d.png"),
            sftp_file.clone(),
            outside.clone(),
        ] {
            let prepared = ThumbnailGenerator::prepare(request(&path)).await.unwrap();
            let made = ThumbnailGenerator::generate(&prepared).unwrap();
            assert_eq!(
                (made.image_width, made.image_height),
                (Some(20), Some(10)),
                "{path:?}"
            );
        }

        let e = drive.join("e.png");
        let task = tokio::spawn(async move { ThumbnailGenerator::prepare(request(&e)).await });
        let picture = tokio::time::timeout(within, held_rx)
            .await
            .expect("prepare never asked the helper about e.png")
            .unwrap();
        task.abort();
        let _ = task.await;
        go_tx.send(()).unwrap();
        let made = tokio::time::timeout(within, made_rx)
            .await
            .expect("the fake helper never tried to make e.png's picture")
            .unwrap();
        assert!(!made);
        assert!(!picture.parent().unwrap().exists());

        let asked = asked.lock().unwrap();
        let paths: Vec<&str> = asked
            .iter()
            .map(|request| request["params"]["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            [
                "My Drive/a.png",
                "My Drive/f.jpg",
                "My Drive/b.png",
                "My Drive/c.png",
                "My Drive/d.png",
                "My Drive/e.png"
            ]
        );
        for request in asked.iter() {
            assert_eq!(request["method"], "thumbnail");
            assert_eq!(request["params"]["provider"], "gdrive");
            assert_eq!(request["params"]["account"], "ana@example.com");
            assert_eq!(request["params"]["size"], 64);
            assert!(Path::new(request["params"]["file"].as_str().unwrap()).is_absolute());
        }
    }

    #[cfg(target_os = "linux")]
    #[ignore = "mounts for real: run src-tauri/test-in-docker.sh"]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_paste_inside_a_real_mount_uses_the_remotes_copy() {
        use std::sync::Arc;

        use marlin_vfs::Provider;

        let _globals = super::testing::GLOBALS.lock().await;
        let _reset = super::testing::Reset;

        let memory = Arc::new(marlin_vfs::MemoryProvider::new());
        memory.add_file(&memory.root(), "a.txt", b"aaa");
        let dir_id = memory.add_folder(&memory.root(), "dir");
        memory.add_file(&dir_id, "b.txt", b"bbb");
        let notes = memory.add_file(&memory.root(), "Notes.document.html", b"page");
        memory.set_read_only(&notes, true);
        let plan = memory.add_file(&memory.root(), "Plan.shortcut.html", b"plan");
        memory.set_read_only(&plan, true);
        memory.add_folder(&memory.root(), "sub");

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
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let point = root.join("mnt");
        std::fs::create_dir(&point).unwrap();
        let mut mount = marlin_fuse::mount(Arc::clone(&vfs), &point).await.unwrap();
        super::testing::mounted("gdrive", "ana@example.com", &point);

        let vfs_for_helper = Arc::clone(&vfs);
        let _asked = super::testing::connect_fake_helper(root.join("h.sock"), move |params| -> super::testing::Answer {
            let vfs = Arc::clone(&vfs_for_helper);
            Box::pin(async move {
                let from = params["from"].as_str().unwrap_or("").to_string();
                let to = params["to"].as_str().unwrap_or("").to_string();
                match vfs.copy(&from, &to).await {
                    Ok(marlin_vfs::Copied::To(path)) => {
                        serde_json::json!({"result": {"copy": "copied", "path": path}})
                    }
                    Ok(marlin_vfs::Copied::NotEligible) => {
                        serde_json::json!({"result": {"copy": "not-eligible"}})
                    }
                    Err(failed) => {
                        let code = if failed.left_part { -1021 } else { -1005 };
                        serde_json::json!({"error": {"code": code, "message": failed.error.to_string()}})
                    }
                }
            })
        })
        .await;

        let place = |source: std::path::PathBuf, to: std::path::PathBuf, kind| {
            tokio::task::spawn_blocking(move || {
                crate::commands::place_local_item(
                    &source,
                    crate::commands::Placement::TransferTo(to),
                    kind,
                )
            })
        };

        let copied = place(
            point.join("a.txt"),
            point.join("sub/a.txt"),
            crate::fs_utils::Transfer::Copy,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(copied.path, point.join("sub/a.txt"));
        assert_eq!(std::fs::read(&copied.path).unwrap(), b"aaa");
        assert_eq!(memory.uploads(), 0);

        let folder = place(
            point.join("dir"),
            point.join("sub/dir"),
            crate::fs_utils::Transfer::Copy,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(folder.path, point.join("sub/dir"));
        assert_eq!(std::fs::read(point.join("sub/dir/b.txt")).unwrap(), b"bbb");
        assert_eq!(memory.uploads(), 0);

        std::fs::write(point.join("new.txt"), b"new").unwrap();
        let fresh = place(
            point.join("new.txt"),
            point.join("sub/new.txt"),
            crate::fs_utils::Transfer::Copy,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(std::fs::read(fresh.path).unwrap(), b"new");

        let outside = tempfile::tempdir().unwrap();
        let moved = place(
            point.join("Notes.document.html"),
            outside.path().join("Notes.document.html"),
            crate::fs_utils::Transfer::Move,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(moved.links_kept, 1);
        assert_eq!(std::fs::read(&moved.path).unwrap(), b"page");
        let listed: Vec<String> = std::fs::read_dir(&point)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            listed.iter().any(|name| name == "Notes.document.html"),
            "{listed:?}"
        );
        // A mount the table does not hold, as before the app has listed the mounts, still keeps a link file.
        super::MOUNTS.lock().unwrap().clear();
        let unknown = place(
            point.join("Plan.shortcut.html"),
            outside.path().join("Plan.shortcut.html"),
            crate::fs_utils::Transfer::Move,
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        assert_eq!(unknown.links_kept, 1);
        assert_eq!(std::fs::read(&unknown.path).unwrap(), b"plan");
        let stored = memory.list(&memory.root()).await.unwrap();
        for name in ["Notes.document.html", "Plan.shortcut.html"] {
            assert!(stored.iter().any(|item| item.name == name), "{name}");
        }

        mount.unmount().await.unwrap();
    }
}
