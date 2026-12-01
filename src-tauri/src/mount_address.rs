//! One resolver between provider addresses and mount paths (decision 0009, choice 2): an address resolves to the mount path that shows it, and a mount path to the address Marlin stores, never the path. Only Google Drive's rules are here: a path in an SFTP or SMB mount is stored as it is until #693 and #696 add theirs.

use std::path::Path;

use marlin_mount_client::protocol::{
    error_codes, methods, Identified, IdentifyParams, LocateParams,
};
use serde::Serialize;

use crate::locations::archive::{build_archive_uri, parse_archive_uri};
use crate::locations::gdrive::parse_gdrive_uri;
use crate::mount_helper::{self, MountCommandError};

/// Where an address opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Resolved {
    /// The path that opens the address: a mount path, or an `archive:` address whose source is one.
    Path { path: String },
    /// The app's mount table holds no mount of the account that is up. Mount it, then ask again. The table is empty until the first command that sends the helper a request, so at launch call `list_mounts` first.
    NotMounted { provider: String, account: String },
    /// The address opens nothing: the mount has no such place, or the address is not one Google Drive can open. `reason` is for the window to show.
    Missing { reason: String },
    /// No mount shows the address: a local path, or an address of a provider that does not open on its mount yet. It opens as it is.
    AsIs,
}

/// The address Marlin stores for a path.
#[derive(Debug, PartialEq, Eq)]
pub struct Stored {
    pub address: String,
    /// The other addresses of the same place, when `address` is a Google Drive ID address: its name address, and below a folder in `Shared with me`, the address the Drive provider gives it under that folder's ID. A folder's view settings and pins can be saved under them.
    pub also: Vec<String>,
}

/// Where `address` opens: its mount path, or why there is none.
pub async fn mount_path(address: &str) -> Result<Resolved, MountCommandError> {
    let Some((scheme, _)) = address.split_once("://") else {
        return Ok(Resolved::AsIs);
    };
    if scheme.eq_ignore_ascii_case("gdrive") {
        return drive_mount_path(address).await;
    }
    if !scheme.eq_ignore_ascii_case("archive") {
        return Ok(Resolved::AsIs);
    }
    let Ok(archive) = parse_archive_uri(address) else {
        return Ok(Resolved::AsIs);
    };
    // The source opens on its own, and the archive opens from where its source does.
    Ok(match Box::pin(mount_path(&archive.src)).await? {
        Resolved::Path { path } => Resolved::Path {
            path: build_archive_uri(&path, &archive.path),
        },
        other => other,
    })
}

/// Where a pasted Google Drive link to the item `id` opens. A link names no account, so this tries each of `accounts` in order.
pub async fn drive_link_path(id: &str, accounts: &[String]) -> Result<Resolved, MountCommandError> {
    let mut best = Fallback::Absent;
    for account in accounts {
        let answer = match mount_helper::mount_up("gdrive", account) {
            None => Fallback::NotMounted(account),
            Some(mount) => match locate(account, id).await {
                Ok(Located::At(rel)) => return Ok(at_mount(&mount.mount_point, &rel)),
                Ok(Located::Absent) => Fallback::Absent,
                Ok(Located::InNoFolder) => Fallback::InNoFolder(account),
                Ok(Located::NotMounted) => Fallback::NotMounted(account),
                Err(error) => Fallback::Failed(error),
            },
        };
        // The first account keeps a tie.
        if answer.rank() > best.rank() {
            best = answer;
        }
    }
    match best {
        Fallback::Absent if accounts.is_empty() => Ok(Resolved::Missing {
            reason: "No Google account is connected. Add one in the sidebar first.".to_string(),
        }),
        Fallback::Absent => Ok(Resolved::Missing {
            reason: "No connected Google account has this Google Drive item.".to_string(),
        }),
        Fallback::InNoFolder(account) => Ok(in_no_folder(account)),
        Fallback::Failed(error) => Err(error),
        Fallback::NotMounted(account) => Ok(not_mounted(account)),
    }
}

/// What a pasted Drive link answers while no account shows the item in a folder. The account with the highest-ranked answer wins.
enum Fallback<'a> {
    /// No account asked has the item.
    Absent,
    /// The account has the item, but its mount shows it in no folder.
    InNoFolder(&'a str),
    /// The helper or Google failed for the account.
    Failed(MountCommandError),
    /// The account is not mounted. Its mount may show the item in a folder, so this ranks highest.
    NotMounted(&'a str),
}

impl Fallback<'_> {
    fn rank(&self) -> u8 {
        match self {
            Self::Absent => 0,
            Self::InNoFolder(_) => 1,
            Self::Failed(_) => 2,
            Self::NotMounted(_) => 3,
        }
    }
}

/// The address Marlin stores for `path`. Any doubt keeps an address that still opens the place.
pub async fn stored_address(path: &str) -> Stored {
    let as_is = Stored {
        address: path.to_string(),
        also: Vec::new(),
    };
    let Some((scheme, _)) = path.split_once("://") else {
        return drive_address(path).await.unwrap_or(as_is);
    };
    if !scheme.eq_ignore_ascii_case("archive") {
        return as_is;
    }
    let Ok(archive) = parse_archive_uri(path) else {
        return as_is;
    };
    let src = Box::pin(stored_address(&archive.src)).await;
    // Rebuilding can encode the rest of the address differently, so only a changed source rebuilds it.
    if src.address == archive.src {
        return as_is;
    }
    Stored {
        address: build_archive_uri(&src.address, &archive.path),
        also: src
            .also
            .iter()
            .map(|other| build_archive_uri(other, &archive.path))
            .collect(),
    }
}

/// Where `address` opens: its mount path, or why there is none.
#[tauri::command]
pub async fn mount_path_of_address(address: String) -> Result<Resolved, MountCommandError> {
    mount_path(&address).await
}

/// Where a pasted Google Drive link to the item `id` opens, trying `accounts` in order.
#[tauri::command]
pub async fn mount_path_of_drive_link(
    id: String,
    accounts: Vec<String>,
) -> Result<Resolved, MountCommandError> {
    drive_link_path(&id, &accounts).await
}

/// The address Marlin stores for `path`.
#[tauri::command]
pub async fn address_of_mount_path(path: String) -> String {
    stored_address(&path).await.address
}

/// Where a `gdrive://` address opens: Google Drive's rules.
async fn drive_mount_path(address: &str) -> Result<Resolved, MountCommandError> {
    let (account, path) = match parse_gdrive_uri(address) {
        Ok(parsed) => parsed,
        Err(reason) => return Ok(Resolved::Missing { reason }),
    };
    let names: Vec<&str> = path.split('/').filter(|name| !name.is_empty()).collect();
    if let Some(name @ ("Starred" | "Recent")) = names.first().copied() {
        return Ok(Resolved::Missing {
            reason: format!(
                "Google Drive's {name} view is not a folder, so the mount does not show it."
            ),
        });
    }
    let Some(mount) = mount_helper::mount_up("gdrive", &account) else {
        return Ok(not_mounted(&account));
    };
    match names.as_slice() {
        [] => Ok(at_mount(&mount.mount_point, "")),
        ["id"] => Ok(Resolved::Missing {
            reason: "The address names no Google Drive ID.".to_string(),
        }),
        // The stored form. Names after the ID are as the Drive provider lists a folder it opened by ID.
        ["id", id, rest @ ..] => {
            let mut rel = match locate(&account, id).await? {
                Located::At(rel) => rel,
                Located::InNoFolder => return Ok(in_no_folder(&account)),
                Located::Absent => {
                    return Ok(Resolved::Missing {
                        reason: format!("{account} has no Google Drive item with the ID {id}."),
                    })
                }
                Located::NotMounted => return Ok(not_mounted(&account)),
            };
            if rest.is_empty() {
                return Ok(at_mount(&mount.mount_point, &rel));
            }
            for name in rest {
                if !rel.is_empty() {
                    rel.push('/');
                }
                rel.push_str(name);
            }
            identified(&account, &mount.mount_point, &rel).await
        }
        // A name address finds the item whose mount name is the same.
        _ => identified(&account, &mount.mount_point, &names.join("/")).await,
    }
}

/// The address of a path in a Google Drive mount: its Drive ID address, or its name address when it has no ID. `None` for a path in no Google Drive mount.
async fn drive_address(path: &str) -> Option<Stored> {
    let owned = path.to_owned();
    // It can touch the disk.
    let mounted = tauri::async_runtime::spawn_blocking(move || {
        mount_helper::holding_on_disk(Path::new(&owned))
    })
    .await
    .ok()
    .flatten()?;
    if mounted.mount.provider != "gdrive" {
        return None;
    }
    let account = mounted.mount.account;
    let by_name = format!("gdrive://{account}/{}", mounted.path);
    let Ok(Identified::Remote {
        reference: Some(id),
    }) = identify(&account, &mounted.path).await
    else {
        // The top, the folders the mount makes, and a file not on Drive yet have no ID. A failed answer keeps the name too, which still opens the place.
        return Some(Stored {
            address: by_name,
            also: Vec::new(),
        });
    };
    let mut also = vec![by_name];
    // The Drive provider opens a folder in Shared with me by its ID, and names what is inside it by the names below that ID.
    if let Some((top, below)) = mounted
        .path
        .strip_prefix("Shared with me/")
        .and_then(|rest| rest.split_once('/'))
    {
        if let Ok(Identified::Remote {
            reference: Some(top_id),
        }) = identify(&account, &format!("Shared with me/{top}")).await
        {
            also.push(format!("gdrive://{account}/id/{top_id}/{below}"));
        }
    }
    Some(Stored {
        address: format!("gdrive://{account}/id/{id}"),
        also,
    })
}

/// What one account's mount says about a Google Drive ID.
enum Located {
    /// The mount shows the item at this mount-relative path.
    At(String),
    /// The account has the item, but the mount shows it in no folder.
    InNoFolder,
    /// The account has no such item.
    Absent,
    /// The account's mount is not up.
    NotMounted,
}

/// Where `account`'s mount shows the Google Drive item `id`, from the helper's `locate`.
async fn locate(account: &str, id: &str) -> Result<Located, MountCommandError> {
    let params = LocateParams {
        provider: "gdrive".to_string(),
        account: account.to_string(),
        reference: id.to_string(),
    };
    match mount_helper::ask(methods::LOCATE, params).await {
        Ok(Some(rel)) => Ok(Located::At(rel)),
        Ok(None) => Ok(Located::InNoFolder),
        Err(error) if error.code == Some(error_codes::NO_SUCH_ITEM) => Ok(Located::Absent),
        Err(error) if error.code == Some(error_codes::NOT_MOUNTED) => Ok(Located::NotMounted),
        Err(error) => Err(error),
    }
}

/// What `account`'s mount has at `rel`, as the helper's `identify` answers.
async fn identify(account: &str, rel: &str) -> Result<Identified, MountCommandError> {
    let params = IdentifyParams {
        provider: "gdrive".to_string(),
        account: account.to_string(),
        path: rel.to_string(),
    };
    mount_helper::ask(methods::IDENTIFY, params).await
}

/// Where `rel` opens: there, when the mount names any item at it.
async fn identified(
    account: &str,
    mount_point: &str,
    rel: &str,
) -> Result<Resolved, MountCommandError> {
    match identify(account, rel).await {
        Ok(_) => Ok(at_mount(mount_point, rel)),
        Err(error) if error.code == Some(error_codes::NO_SUCH_ITEM) => Ok(Resolved::Missing {
            reason: format!("The Google Drive mount of {account} has nothing at {rel}."),
        }),
        Err(error) if error.code == Some(error_codes::NOT_MOUNTED) => Ok(not_mounted(account)),
        Err(error) => Err(error),
    }
}

/// The answer for an account whose mount is not up.
fn not_mounted(account: &str) -> Resolved {
    Resolved::NotMounted {
        provider: "gdrive".to_string(),
        account: account.to_string(),
    }
}

/// The answer for an item `account` has, but that its mount shows in no folder.
fn in_no_folder(account: &str) -> Resolved {
    Resolved::Missing {
        reason: format!(
            "{account} has this Google Drive item, but the mount shows it in no folder."
        ),
    }
}

/// The mount point with `rel` under it. An empty `rel` is the mount point.
fn at_mount(mount_point: &str, rel: &str) -> Resolved {
    let path = if rel.is_empty() {
        mount_point.to_string()
    } else {
        format!("{mount_point}/{rel}")
    };
    Resolved::Path { path }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use marlin_mount_client::protocol::{MountState, MountStatus};
    use serde_json::{json, Value};

    use super::{drive_link_path, mount_path, stored_address, Resolved, Stored};
    use crate::locations::archive::build_archive_uri;
    use crate::mount_helper::testing::{self, Answer};

    const ACCOUNT: &str = "ana@example.com";

    struct Drive {
        _dir: tempfile::TempDir,
        dir: PathBuf,
        mount_point: String,
    }

    fn drive() -> Drive {
        let dir = tempfile::tempdir().unwrap();
        let mount_point = dir.path().join("gdrive-ana@example.com");
        std::fs::create_dir_all(&mount_point).unwrap();
        let mount_point = mount_point.to_str().unwrap().to_string();
        testing::mounted("gdrive", ACCOUNT, Path::new(&mount_point));
        Drive {
            dir: dir.path().to_path_buf(),
            _dir: dir,
            mount_point,
        }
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

    async fn connect(
        dir: &Path,
        socket: &str,
        answer: impl Fn(Value) -> Value + Send + 'static,
    ) -> Arc<Mutex<Vec<Value>>> {
        testing::connect_fake_helper(dir.join(socket), move |params| -> Answer {
            let value = answer(params);
            Box::pin(async move { value })
        })
        .await
    }

    #[tokio::test]
    async fn a_name_address_opens_the_path_the_mount_shows() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let asked = connect(
            &drive.dir,
            "h.sock",
            |_| json!({"result": {"item": "remote", "ref": "projects"}}),
        )
        .await;

        let opened = format!("{}/My Drive/Projects", drive.mount_point);
        let address = format!("gdrive://{ACCOUNT}/My Drive/Projects");
        assert_eq!(
            mount_path(&address).await.unwrap(),
            Resolved::Path {
                path: opened.clone()
            }
        );
        assert_eq!(
            mount_path(&format!("{address}/")).await.unwrap(),
            Resolved::Path { path: opened }
        );
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert_eq!(request["method"], "identify");
            assert_eq!(request["params"]["provider"], "gdrive");
            assert_eq!(request["params"]["account"], ACCOUNT);
            assert_eq!(request["params"]["path"], "My Drive/Projects");
        }
    }

    #[tokio::test]
    async fn the_account_top_opens_the_mount_point_and_asks_nothing() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let opened = Resolved::Path {
            path: drive.mount_point,
        };
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}")).await.unwrap(),
            opened
        );
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/")).await.unwrap(),
            opened
        );
    }

    #[tokio::test]
    async fn an_id_address_opens_where_locate_finds_the_item() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let asked = connect(&drive.dir, "h.sock", |params| {
            if params.get("ref").is_some() {
                json!({"result": "Shared with me/Plans"})
            } else {
                json!({"result": {"item": "remote", "ref": "nested"}})
            }
        })
        .await;

        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/shared-folder"))
                .await
                .unwrap(),
            Resolved::Path {
                path: format!("{}/Shared with me/Plans", drive.mount_point)
            }
        );
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["method"], "locate");
        assert_eq!(requests[0]["params"]["ref"], "shared-folder");

        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/shared-folder/nested.txt"))
                .await
                .unwrap(),
            Resolved::Path {
                path: format!("{}/Shared with me/Plans/nested.txt", drive.mount_point)
            }
        );
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1]["method"], "locate");
        assert_eq!(requests[2]["method"], "identify");
        assert_eq!(
            requests[2]["params"]["path"],
            "Shared with me/Plans/nested.txt"
        );
    }

    #[tokio::test]
    async fn a_drive_address_says_when_the_item_or_the_mount_is_missing() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();

        connect(&drive.dir, "null.sock", |_| json!({"result": null})).await;
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/shared-folder"))
                .await
                .unwrap(),
            Resolved::Missing {
                reason: format!(
                    "{ACCOUNT} has this Google Drive item, but the mount shows it in no folder."
                )
            }
        );

        connect(
            &drive.dir,
            "gone.sock",
            |_| json!({"error": {"code": -1019, "message": "no"}}),
        )
        .await;
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/missing-id"))
                .await
                .unwrap(),
            Resolved::Missing {
                reason: format!("{ACCOUNT} has no Google Drive item with the ID missing-id.")
            }
        );

        connect(
            &drive.dir,
            "name.sock",
            |_| json!({"error": {"code": -1019, "message": "no"}}),
        )
        .await;
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/My Drive/missing"))
                .await
                .unwrap(),
            Resolved::Missing {
                reason: format!(
                    "The Google Drive mount of {ACCOUNT} has nothing at My Drive/missing."
                )
            }
        );

        connect(
            &drive.dir,
            "down-id.sock",
            |_| json!({"error": {"code": -1018, "message": "no"}}),
        )
        .await;
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/shared-folder"))
                .await
                .unwrap(),
            Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: ACCOUNT.to_string(),
            }
        );
        connect(
            &drive.dir,
            "down-name.sock",
            |_| json!({"error": {"code": -1018, "message": "no"}}),
        )
        .await;
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/My Drive/missing"))
                .await
                .unwrap(),
            Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: ACCOUNT.to_string(),
            }
        );

        connect(
            &drive.dir,
            "offline.sock",
            |_| json!({"error": {"code": -1014, "message": "no"}}),
        )
        .await;
        let error = mount_path(&format!("gdrive://{ACCOUNT}/My Drive/missing"))
            .await
            .unwrap_err();
        assert_eq!(error.code, Some(-1014));
    }

    #[tokio::test]
    async fn starred_and_recent_and_a_bare_id_open_nothing() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        for (address, name) in [
            (format!("gdrive://{ACCOUNT}/Starred"), "Starred"),
            (format!("gdrive://{ACCOUNT}/Starred/x"), "Starred"),
            (format!("gdrive://{ACCOUNT}/Recent"), "Recent"),
        ] {
            assert_eq!(
                mount_path(&address).await.unwrap(),
                Resolved::Missing {
                    reason: format!(
                        "Google Drive's {name} view is not a folder, so the mount does not show it."
                    )
                }
            );
        }

        let _drive = drive();
        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id")).await.unwrap(),
            Resolved::Missing {
                reason: "The address names no Google Drive ID.".to_string()
            }
        );
    }

    #[tokio::test]
    async fn an_account_with_no_mount_that_is_up_is_not_mounted() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let address = format!("gdrive://{ACCOUNT}/My Drive");
        assert_eq!(
            mount_path(&address).await.unwrap(),
            Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: ACCOUNT.to_string(),
            }
        );

        let dir = tempfile::tempdir().unwrap();
        let mount_point = dir.path().join("gdrive-ana@example.com");
        std::fs::create_dir_all(&mount_point).unwrap();
        testing::status_changed(&status(
            ACCOUNT,
            mount_point.to_str().unwrap(),
            MountState::Starting,
        ));
        assert_eq!(
            mount_path(&address).await.unwrap(),
            Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: ACCOUNT.to_string(),
            }
        );
    }

    #[tokio::test]
    async fn a_path_no_drive_mount_shows_stays_as_it_is() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        for address in ["/tmp/x", "smb://nas/share/x", "sftp://u@h/x"] {
            assert_eq!(mount_path(address).await.unwrap(), Resolved::AsIs);
            assert_eq!(
                stored_address(address).await,
                Stored {
                    address: address.to_string(),
                    also: Vec::new(),
                }
            );
        }
    }

    #[tokio::test]
    async fn an_id_address_round_trips_through_a_duplicated_name() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let asked = connect(&drive.dir, "h.sock", |params| {
            if params.get("ref").is_some() {
                json!({"result": "My Drive/same (2).txt"})
            } else {
                json!({"result": {"item": "remote", "ref": "same-2"}})
            }
        })
        .await;

        let path = format!("{}/My Drive/same (2).txt", drive.mount_point);
        assert_eq!(
            stored_address(&path).await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/id/same-2"),
                also: vec![format!("gdrive://{ACCOUNT}/My Drive/same (2).txt")],
            }
        );
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["method"], "identify");
        assert_eq!(requests[0]["params"]["path"], "My Drive/same (2).txt");

        assert_eq!(
            mount_path(&format!("gdrive://{ACCOUNT}/id/same-2"))
                .await
                .unwrap(),
            Resolved::Path { path }
        );
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1]["method"], "locate");
        assert_eq!(requests[1]["params"]["ref"], "same-2");
    }

    #[tokio::test]
    async fn a_percent_in_a_name_is_kept_as_the_mount_shows_it() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let asked = connect(&drive.dir, "h.sock", |_| json!({"result": {"item": "new"}})).await;

        let path = format!("{}/My Drive/a%2Fb.txt", drive.mount_point);
        let address = format!("gdrive://{ACCOUNT}/My Drive/a%2Fb.txt");
        assert_eq!(
            stored_address(&path).await,
            Stored {
                address: address.clone(),
                also: Vec::new(),
            }
        );
        assert_eq!(mount_path(&address).await.unwrap(), Resolved::Path { path });
        let requests = asked.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], "identify");
        assert_eq!(requests[1]["method"], "identify");
        assert_eq!(requests[0]["params"]["path"], "My Drive/a%2Fb.txt");
        assert_eq!(requests[1]["params"]["path"], "My Drive/a%2Fb.txt");
    }

    #[tokio::test]
    async fn the_top_and_a_top_folder_are_stored_by_name() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        connect(&drive.dir, "h.sock", |params| {
            if params["path"] == "My Drive/missing" {
                json!({"error": {"code": -1014, "message": "no"}})
            } else {
                json!({"result": {"item": "remote"}})
            }
        })
        .await;

        assert_eq!(
            stored_address(&drive.mount_point).await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/"),
                also: Vec::new(),
            }
        );
        assert_eq!(
            stored_address(&format!("{}/My Drive", drive.mount_point)).await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/My Drive"),
                also: Vec::new(),
            }
        );
        assert_eq!(
            stored_address(&format!("{}/My Drive/missing", drive.mount_point)).await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/My Drive/missing"),
                also: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn a_folder_inside_a_shared_folder_is_also_known_by_the_shared_folders_id() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        connect(&drive.dir, "h.sock", |params| {
            let reference = match params["path"].as_str() {
                Some("Shared with me/Plans") => "shared-folder",
                _ => "budgets",
            };
            json!({"result": {"item": "remote", "ref": reference}})
        })
        .await;

        // The Drive provider names a folder below `Plans` as `/id/<Plans' ID>/<names>`.
        assert_eq!(
            stored_address(&format!(
                "{}/Shared with me/Plans/Budgets/2026",
                drive.mount_point
            ))
            .await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/id/budgets"),
                also: vec![
                    format!("gdrive://{ACCOUNT}/Shared with me/Plans/Budgets/2026"),
                    format!("gdrive://{ACCOUNT}/id/shared-folder/Budgets/2026"),
                ],
            }
        );
        // The shared folder itself has the same ID address there.
        assert_eq!(
            stored_address(&format!("{}/Shared with me/Plans", drive.mount_point)).await,
            Stored {
                address: format!("gdrive://{ACCOUNT}/id/shared-folder"),
                also: vec![format!("gdrive://{ACCOUNT}/Shared with me/Plans")],
            }
        );
    }

    #[tokio::test]
    async fn an_id_address_opens_at_the_mount_the_account_has_now() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        connect(&drive.dir, "h.sock", |params| {
            if params.get("ref").is_some() {
                json!({"result": "My Drive/Renamed"})
            } else {
                json!({"result": {"item": "remote", "ref": "P"}})
            }
        })
        .await;

        let stored = stored_address(&format!("{}/My Drive/Projects", drive.mount_point)).await;
        assert_eq!(stored.address, format!("gdrive://{ACCOUNT}/id/P"));

        let elsewhere = drive.dir.join("elsewhere").join("gdrive-ana@example.com");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let elsewhere = elsewhere.to_str().unwrap().to_string();
        testing::status_changed(&status(ACCOUNT, &elsewhere, MountState::Mounted));
        assert_eq!(
            mount_path(&stored.address).await.unwrap(),
            Resolved::Path {
                path: format!("{elsewhere}/My Drive/Renamed")
            }
        );
    }

    #[tokio::test]
    async fn an_archive_in_a_drive_mount_stores_and_opens_its_source() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        connect(&drive.dir, "h.sock", |params| {
            if params.get("ref").is_some() {
                json!({"result": "My Drive/z.zip"})
            } else {
                json!({"result": {"item": "remote", "ref": "Z"}})
            }
        })
        .await;

        // The parser stores the internal path with a leading `/`.
        let inside = "/docs";
        let input = build_archive_uri(&format!("{}/My Drive/z.zip", drive.mount_point), "docs");
        let stored = stored_address(&input).await;
        assert_eq!(
            stored.address,
            build_archive_uri(&format!("gdrive://{ACCOUNT}/id/Z"), inside)
        );
        assert_eq!(
            stored.also,
            vec![build_archive_uri(
                &format!("gdrive://{ACCOUNT}/My Drive/z.zip"),
                inside
            )]
        );
        assert_eq!(
            mount_path(&build_archive_uri(
                &format!("gdrive://{ACCOUNT}/id/Z"),
                "docs"
            ))
            .await
            .unwrap(),
            Resolved::Path {
                path: build_archive_uri(&format!("{}/My Drive/z.zip", drive.mount_point), inside)
            }
        );

        let local = build_archive_uri("/tmp/plain.zip", "docs");
        assert_eq!(mount_path(&local).await.unwrap(), Resolved::AsIs);
        assert_eq!(
            stored_address(&local).await,
            Stored {
                address: local,
                also: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn an_archive_in_a_drive_mount_is_read_from_the_mount() {
        use std::io::Write;

        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let drive = drive();
        let zip_path = Path::new(&drive.mount_point).join("My Drive").join("z.zip");
        std::fs::create_dir_all(zip_path.parent().unwrap()).unwrap();
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.add_directory("docs/", options).unwrap();
        writer.start_file("docs/readme.txt", options).unwrap();
        writer.write_all(b"hello").unwrap();
        writer.finish().unwrap();

        let asked = connect(
            &drive.dir,
            "h.sock",
            |_| json!({"result": "My Drive/z.zip"}),
        )
        .await;

        // No Google account is saved here, so only the mount can have given the bytes.
        let uri = build_archive_uri(&format!("gdrive://{ACCOUNT}/id/Z"), "/");
        let (provider, location) =
            crate::locations::resolve_location(crate::locations::LocationInput::Raw(uri)).unwrap();
        let listed = provider.read_directory(&location).await.unwrap();
        assert_eq!(
            listed
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["docs"]
        );
        // The listing and its entries name the mount path, so opening an entry, or its thumbnail, asks the helper nothing.
        let opened = build_archive_uri(&zip_path.to_string_lossy(), "/");
        assert_eq!(listed.location.raw, opened);
        assert_eq!(
            listed.entries[0].path,
            build_archive_uri(&zip_path.to_string_lossy(), "/docs")
        );
        let entry = crate::locations::archive::extract_archive_entry_to_temp(&build_archive_uri(
            &zip_path.to_string_lossy(),
            "/docs/readme.txt",
        ))
        .await
        .unwrap();
        assert_eq!(std::fs::read(entry).unwrap(), b"hello");
        assert_eq!(asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_drive_link_tries_each_account() {
        let _globals = testing::GLOBALS.lock().await;
        let _reset = testing::Reset;
        let dir = tempfile::tempdir().unwrap();
        let ana = dir.path().join("gdrive-ana@example.com");
        let bo = dir.path().join("gdrive-bo@example.com");
        std::fs::create_dir_all(&ana).unwrap();
        std::fs::create_dir_all(&bo).unwrap();
        let ana = ana.to_str().unwrap().to_string();
        let bo = bo.to_str().unwrap().to_string();
        testing::mounted("gdrive", ACCOUNT, Path::new(&ana));
        testing::mounted("gdrive", "bo@example.com", Path::new(&bo));

        let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let phase_answer = Arc::clone(&phase);
        connect(dir.path(), "h.sock", move |params| {
            let phase = phase_answer.load(std::sync::atomic::Ordering::Relaxed);
            let account = params["account"].as_str().unwrap_or("");
            if phase == 0 && account == "bo@example.com" {
                json!({"result": "My Drive/x"})
            } else {
                json!({"error": {"code": -1019, "message": "no"}})
            }
        })
        .await;

        let accounts = vec![ACCOUNT.to_string(), "bo@example.com".to_string()];
        assert_eq!(
            drive_link_path("x", &accounts).await.unwrap(),
            Resolved::Path {
                path: format!("{bo}/My Drive/x")
            }
        );

        testing::status_changed(&status(ACCOUNT, &ana, MountState::Unmounted));
        phase.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            drive_link_path("x", &accounts).await.unwrap(),
            Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: ACCOUNT.to_string(),
            }
        );

        testing::mounted("gdrive", ACCOUNT, Path::new(&ana));
        assert_eq!(
            drive_link_path("x", &accounts).await.unwrap(),
            Resolved::Missing {
                reason: "No connected Google account has this Google Drive item.".to_string()
            }
        );
        assert_eq!(
            drive_link_path("x", &[]).await.unwrap(),
            Resolved::Missing {
                reason: "No Google account is connected. Add one in the sidebar first.".to_string()
            }
        );
    }

    #[test]
    fn resolved_serializes_with_a_kind() {
        assert_eq!(
            serde_json::to_value(Resolved::Path {
                path: "/m".to_string()
            })
            .unwrap(),
            json!({"kind": "path", "path": "/m"})
        );
        assert_eq!(
            serde_json::to_value(Resolved::NotMounted {
                provider: "gdrive".to_string(),
                account: "a".to_string(),
            })
            .unwrap(),
            json!({"kind": "notMounted", "provider": "gdrive", "account": "a"})
        );
        assert_eq!(
            serde_json::to_value(Resolved::Missing {
                reason: "r".to_string()
            })
            .unwrap(),
            json!({"kind": "missing", "reason": "r"})
        );
        assert_eq!(
            serde_json::to_value(Resolved::AsIs).unwrap(),
            json!({"kind": "asIs"})
        );
    }
}
