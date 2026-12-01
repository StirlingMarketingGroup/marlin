//! The wire types and the client the app uses to control the mount helper.

use std::path::PathBuf;

pub mod mount_name;
pub mod protocol;

// A dev build, one with debug assertions, runs a helper of its own with its own socket, spool, and mount folder or prefix, so a developer's mounts never mix with those of an installed Marlin (#541).

/// The name of the folder that holds the helper's socket and spool.
const HELPER_FOLDER: &str = if cfg!(debug_assertions) {
    "marlin-dev"
} else {
    "marlin"
};

/// `mount.sock` in the helper's folder under the runtime folder, or under the local data folder when there is none.
///
/// The helper uses this same path, so the app and the helper cannot disagree.
pub fn default_socket() -> Option<PathBuf> {
    let folder = dirs::runtime_dir().or_else(dirs::data_local_dir)?;
    Some(folder.join(HELPER_FOLDER).join("mount.sock"))
}

/// The helper's mount folder: `~/Library/CloudStorage` on macOS (decision 0020). Elsewhere `~/Marlin`, or `~/Marlin Dev` with debug assertions (decision 0001, choice 5).
pub fn default_root() -> Option<PathBuf> {
    let folder = if cfg!(target_os = "macos") {
        "Library/CloudStorage"
    } else if cfg!(debug_assertions) {
        "Marlin Dev"
    } else {
        "Marlin"
    };
    Some(dirs::home_dir()?.join(folder))
}

/// What the helper puts before each mount's name to make its folder's name.
///
/// On macOS that is `Marlin-`, or `MarlinDev-` in a dev build, so a dev build's mounts never mix with an installed Marlin's (#541). Elsewhere it is empty.
pub fn default_prefix() -> &'static str {
    if !cfg!(target_os = "macos") {
        ""
    } else if cfg!(debug_assertions) {
        "MarlinDev-"
    } else {
        "Marlin-"
    }
}

/// `spool` in the helper's folder under the data folder. A data folder, never a cache folder (decision 0005, choice 10). On macOS a release build's folder also holds the app's own files and the socket.
pub fn default_spool() -> Option<PathBuf> {
    Some(dirs::data_dir()?.join(HELPER_FOLDER).join("spool"))
}

/// The file that lists the mount points the helper made (decision 0020). It sits beside the spool.
pub fn default_mount_points() -> Option<PathBuf> {
    Some(
        dirs::data_dir()?
            .join(HELPER_FOLDER)
            .join("mount-points.json"),
    )
}

#[cfg(unix)]
mod client;

#[cfg(unix)]
pub use client::{ask_to_stop, shutdown, Client, ClientError, Event, Start};

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::path::Path;

    #[test]
    fn a_dev_build_has_paths_of_its_own() {
        let socket = super::default_socket().unwrap();
        assert!(socket.ends_with(Path::new("marlin-dev").join("mount.sock")));
        assert!(super::default_spool()
            .unwrap()
            .ends_with(Path::new("marlin-dev").join("spool")));
        assert!(super::default_mount_points()
            .unwrap()
            .ends_with(Path::new("marlin-dev").join("mount-points.json")));
        if cfg!(target_os = "macos") {
            assert!(super::default_root()
                .unwrap()
                .ends_with(Path::new("Library").join("CloudStorage")));
            assert_eq!(super::default_prefix(), "MarlinDev-");
        } else {
            assert_eq!(
                super::default_root().unwrap().file_name().unwrap(),
                "Marlin Dev"
            );
            assert_eq!(super::default_prefix(), "");
        }
    }
}
