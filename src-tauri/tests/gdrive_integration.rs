//! Manual Google Drive tests (not run in CI).
//!
//! These tests call the live Drive API as the first account Marlin lists. That is the service
//! account when `GOOGLE_SERVICE_ACCOUNT_KEY_FILE` is set, and otherwise the first Google account
//! connected in Marlin. They read that account's sign-in from the OS keychain, so macOS may ask
//! to allow it.
//!
//! Start Marlin once before the first run. If the accounts file still holds tokens from an older
//! version, the app should be the one that moves them into the keychain, not the test binary.
//!
//! Run:
//! - `cargo test -p marlin --test gdrive_integration -- --ignored --nocapture`
//! - The two file ID tests also need `MARLIN_GDRIVE_TEST_FILE_ID`, the ID of a folder the account can open.
//! - `gdrive_by_id_paths_walk_to_the_named_item` changes the account: it makes a folder
//!   `Marlin cut test {time}` at the top of My Drive, works inside it, and trashes it at the end.
//!   Run it alone with `-- --ignored --nocapture gdrive_by_id_paths_walk_to_the_named_item`.

use app_lib::locations::gdrive::provider::{
    download_file_to_temp, get_file_id_by_path, get_folder_id_by_path, resolve_file_id_to_path,
    upload_file_to_gdrive,
};
use app_lib::locations::gdrive::{get_google_accounts, GoogleDriveProvider};
use app_lib::locations::{Location, LocationProvider};

fn account_email() -> String {
    app_lib::ensure_rustls_crypto_provider();
    get_google_accounts()
        .expect("Failed to read the Google accounts")
        .first()
        .expect("Connect a Google account in Marlin to run this test")
        .email
        .clone()
}

fn file_id() -> String {
    std::env::var("MARLIN_GDRIVE_TEST_FILE_ID")
        .expect("Set MARLIN_GDRIVE_TEST_FILE_ID to run this test")
}

fn location(raw: &str) -> Location {
    Location::parse(raw).expect("Invalid Google Drive URL")
}

#[tokio::test]
#[ignore]
async fn gdrive_can_list_the_account_root() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();

    let entries = provider
        .read_directory(&location(&format!("gdrive://{email}/")))
        .await
        .expect("Failed to list the account root");

    let names: Vec<_> = entries.entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"My Drive"), "{names:?}");
    assert!(names.contains(&"Shared with me"), "{names:?}");
}

#[tokio::test]
#[ignore]
async fn gdrive_can_list_my_drive() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();

    provider
        .read_directory(&location(&format!("gdrive://{email}/My Drive")))
        .await
        .expect("Failed to list My Drive");
}

#[tokio::test]
#[ignore]
async fn gdrive_can_open_a_folder_shared_with_me() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();

    let shared = provider
        .read_directory(&location(&format!("gdrive://{email}/Shared with me")))
        .await
        .expect("Failed to list Shared with me");

    let Some(folder) = shared.entries.iter().find(|e| e.is_directory) else {
        println!("No folder in Shared with me, so there is nothing to open");
        return;
    };

    provider
        .read_directory(&location(&folder.path))
        .await
        .unwrap_or_else(|err| panic!("Failed to open {}: {err}", folder.path));
}

#[tokio::test]
#[ignore]
async fn gdrive_can_resolve_a_file_id_to_a_path() {
    app_lib::ensure_rustls_crypto_provider();
    let provider = GoogleDriveProvider::default();

    let (_email, path) = resolve_file_id_to_path(&file_id())
        .await
        .expect("Failed to resolve the file ID");

    provider
        .read_directory(&location(&path))
        .await
        .unwrap_or_else(|err| panic!("Failed to list {path}: {err}"));
}

#[tokio::test]
#[ignore]
async fn gdrive_can_open_a_folder_by_id() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();

    provider
        .read_directory(&location(&format!("gdrive://{email}/id/{}", file_id())))
        .await
        .expect("Failed to open the folder by its ID");
}

#[tokio::test]
#[ignore]
async fn gdrive_finds_a_file_shared_with_me_by_its_path() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();

    let shared = provider
        .read_directory(&location(&format!("gdrive://{email}/Shared with me")))
        .await
        .expect("Failed to list Shared with me");
    let Some(file) = shared.entries.iter().find(|e| !e.is_directory) else {
        println!("No file at the top of Shared with me, so there is nothing to look up");
        return;
    };

    // The lookup lands on the shared file, not on a My Drive file of the same name.
    let metadata = provider
        .get_file_metadata(&location(&file.path))
        .await
        .expect("Failed to read the shared file");
    // A fixed message: a failure prints no file ID.
    assert!(
        metadata.remote_id == file.remote_id,
        "the lookup found another file than the one listed"
    );
}

#[tokio::test]
#[ignore]
async fn gdrive_by_id_paths_walk_to_the_named_item() {
    let email = account_email();
    let provider = GoogleDriveProvider::default();
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let top = format!("Marlin cut test {time}");
    let top_path = format!("gdrive://{email}/My Drive/{top}");
    provider
        .create_directory(&location(&top_path))
        .await
        .expect("Failed to make the test folder");

    let result = walk_by_id_paths(&email, &provider, &top).await;
    // The test folder goes to the trash whatever happened inside it.
    let trashed = provider.delete(&location(&top_path)).await;
    result.unwrap();
    trashed.expect("Failed to trash the test folder");
}

async fn walk_by_id_paths(
    email: &str,
    provider: &GoogleDriveProvider,
    top: &str,
) -> Result<(), String> {
    let top_id = get_folder_id_by_path(email, &format!("/My Drive/{top}")).await?;

    let local = std::env::temp_dir().join(format!("marlin-cut-test-{top_id}.txt"));
    std::fs::write(&local, "one\n").map_err(|e| e.to_string())?;
    let uploaded = upload_file_to_gdrive(email, &local, &top_id, "note.txt").await;
    let _ = std::fs::remove_file(&local);
    uploaded?;

    // A by-ID path names the file under the folder's ID, and the metadata keeps that address.
    let address = format!("/id/{top_id}/note.txt");
    let note = format!("gdrive://{email}{address}");
    let metadata = provider.get_file_metadata(&location(&note)).await?;
    if metadata.name != "note.txt" || metadata.size != 4 || metadata.path != note {
        return Err(format!(
            "metadata of {note}: name {}, size {}, path {}",
            metadata.name, metadata.size, metadata.path
        ));
    }

    let note_id = get_file_id_by_path(email, &address).await?;
    let downloaded = download_file_to_temp(email, &note_id, "note.txt").await?;
    let text = std::fs::read_to_string(&downloaded).map_err(|e| e.to_string())?;
    if text != "one\n" {
        return Err(format!("downloaded {downloaded} holds {text:?}"));
    }

    // The delete trashes the file and leaves the folder.
    provider.delete(&location(&note)).await?;
    let after = provider
        .read_directory(&location(&format!("gdrive://{email}/My Drive/{top}")))
        .await?;
    if !after.entries.is_empty() {
        let names: Vec<_> = after.entries.iter().map(|entry| entry.name.as_str()).collect();
        return Err(format!("the test folder still holds {names:?}"));
    }
    Ok(())
}
