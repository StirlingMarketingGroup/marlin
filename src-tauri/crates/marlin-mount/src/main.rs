//! Mount helper binary. One process per socket, spoken to over that Unix socket.

#[cfg(all(feature = "app-test", not(debug_assertions)))]
compile_error!("The `app-test` feature points the helper at a test keychain and a fake Google. Build it in debug only.");

#[cfg(not(unix))]
fn main() {
    eprintln!("marlin-mount does not run on this OS yet (issue #375)");
    std::process::exit(1);
}

#[cfg(unix)]
#[tokio::main]
async fn main() {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use marlin_mount::{log, BindError, Config, LinkedProviders, OsAdapter, Server, SmbConfig};
    use tokio::signal::unix::{signal, SignalKind};

    // The test build keeps secrets in the test keychain it shares with the test app, never the real one.
    #[cfg(feature = "app-test")]
    marlin_test_keychain::install_for_app_test();

    let mut socket = None;
    let mut root = None;
    let mut prefix = None;
    let mut mount_points = None;
    let mut spool = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                let Some(value) = args.next() else {
                    usage();
                };
                socket = Some(PathBuf::from(value));
            }
            "--root" => {
                let Some(value) = args.next() else {
                    usage();
                };
                root = Some(PathBuf::from(value));
            }
            "--prefix" => {
                let Some(value) = args.next() else {
                    usage();
                };
                prefix = Some(value);
            }
            "--mount-points" => {
                let Some(value) = args.next() else {
                    usage();
                };
                mount_points = Some(PathBuf::from(value));
            }
            "--spool" => {
                let Some(value) = args.next() else {
                    usage();
                };
                spool = Some(PathBuf::from(value));
            }
            _ => usage(),
        }
    }

    let own_socket = socket.as_deref().is_some_and(|given| {
        std::path::absolute(given).ok()
            != marlin_mount_client::default_socket().and_then(|path| std::path::absolute(path).ok())
    });
    // A helper with its own root or socket is a second helper. On the default root or list it would sweep and rewrite the first helper's mount points.
    let second_helper = root.is_some() || own_socket;
    if second_helper && (root.is_none() || mount_points.is_none()) {
        usage();
    }
    // The prefix is the start of a folder name, so a `/` would put the mount point outside the mount folder.
    if prefix.as_deref().is_some_and(|prefix| prefix.contains('/')) {
        usage();
    }

    // Only the first helper's mount folder is macOS's own `~/Library/CloudStorage`.
    #[cfg(all(target_os = "macos", not(feature = "app-test")))]
    let cloud_storage = (!second_helper)
        .then(marlin_mount_client::default_root)
        .flatten();

    let socket = socket.or_else(marlin_mount_client::default_socket);
    let root = root.or_else(marlin_mount_client::default_root);
    let prefix = prefix.unwrap_or_else(|| marlin_mount_client::default_prefix().to_string());
    let mount_points = mount_points.or_else(marlin_mount_client::default_mount_points);
    // The list keeps absolute paths, and a relative root would make them depend on the working folder.
    let root = root.and_then(|path| std::path::absolute(&path).ok());
    let mount_points = mount_points.and_then(|path| std::path::absolute(&path).ok());
    let spool = spool.or_else(marlin_mount_client::default_spool);
    let servers = marlin_sftp::servers_path().ok();
    let known_hosts = marlin_sftp::known_hosts_path().ok();
    let smb_servers = marlin_smb_client::servers_path().ok();
    let (
        Some(socket),
        Some(root),
        Some(mount_points),
        Some(spool),
        Some(servers),
        Some(known_hosts),
        Some(smb_servers),
    ) = (
        socket,
        root,
        mount_points,
        spool,
        servers,
        known_hosts,
        smb_servers,
    )
    else {
        log::write("error", "helper.no_home_folder", serde_json::Value::Null);
        std::process::exit(1);
    };

    // The test build talks to the fake Google only.
    #[cfg(feature = "app-test")]
    let (drive, oauth_client) = (
        marlin_gdrive::app_test::drive_config(),
        marlin_gdrive::app_test::oauth_client,
    );
    #[cfg(not(feature = "app-test"))]
    let (drive, oauth_client) = (
        marlin_gdrive::Config::default(),
        marlin_gdrive::OAuthClient::load,
    );

    let server = match Server::bind(
        Config {
            socket,
            root,
            prefix,
            mount_points,
            spool,
            options: marlin_vfs::Options::default(),
        },
        Arc::new(OsAdapter),
        Arc::new(LinkedProviders::new(
            drive,
            oauth_client,
            marlin_sftp::Config {
                servers,
                known_hosts,
                // One minute: often enough to see a fix made on the server, rarely enough that OpenSSH does not penalize the address.
                retry_after: Duration::from_secs(60),
            },
            SmbConfig {
                // Only the file beside the helper, never `PATH` (decision 0006).
                binary: std::env::current_exe()
                    .ok()
                    .map(|exe| exe.with_file_name("marlin-smb")),
                servers: smb_servers,
            },
        )),
    ) {
        Ok(server) => server,
        // Another helper owns the mounts. A second one must never take them over.
        Err(BindError::AlreadyRunning) => {
            log::write("info", "helper.already_running", serde_json::Value::Null);
            std::process::exit(0);
        }
        Err(error) => {
            log::write(
                "error",
                "helper.bind_failed",
                serde_json::json!({"message": error.to_string()}),
            );
            std::process::exit(1);
        }
    };

    // A helper that cannot take its socket makes nothing.
    #[cfg(all(target_os = "macos", not(feature = "app-test")))]
    if let Some(cloud_storage) = cloud_storage {
        make_cloud_storage(&cloud_storage);
    }

    let mut sigterm = signal(SignalKind::terminate()).expect("sigterm");
    let mut sigint = signal(SignalKind::interrupt()).expect("sigint");
    server
        .run(async move {
            tokio::select! {
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
        })
        .await;
}

/// Makes a missing `~/Library/CloudStorage` with the mode and the access list macOS gives it (decision 0020). `create` is not recursive and fails with `AlreadyExists` when the folder is there, so only one call ever makes it. The test build's home folder is a temporary one its test must be able to delete, so that build never calls this.
#[cfg(all(target_os = "macos", not(feature = "app-test")))]
fn make_cloud_storage(root: &std::path::Path) {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let warn = |message: String| {
        marlin_mount::log::write(
            "warn",
            "helper.mount_folder_acl",
            serde_json::json!({"message": message}),
        );
    };
    if let Err(error) = std::fs::DirBuilder::new().mode(0o755).create(root) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            warn(error.to_string());
        }
        return;
    }
    // A umask can narrow the mode `create` asked for.
    if let Err(error) = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o755)) {
        warn(error.to_string());
        return;
    }
    // `.output()`, not `.status()`, so chmod's stderr never reaches the helper's log file, which holds JSON lines.
    let chmod = std::process::Command::new("/bin/chmod")
        .arg("+a")
        .arg("group:everyone deny delete")
        .arg(root)
        .output();
    let message = match chmod {
        Ok(output) if output.status.success() => return,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let trimmed = stderr.trim();
            if trimmed.is_empty() {
                output.status.to_string()
            } else {
                trimmed.to_string()
            }
        }
        Err(error) => error.to_string(),
    };
    warn(message);
}

#[cfg(unix)]
fn usage() -> ! {
    eprintln!(
        "usage: marlin-mount [--socket <path>] [--root <path>] [--prefix <text>] [--mount-points <file>] [--spool <path>]\n--root needs --mount-points\n--socket other than the default also needs --root and --mount-points\n--prefix holds no /"
    );
    std::process::exit(2);
}

#[cfg(all(test, target_os = "macos", not(feature = "app-test")))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    /// Removes the access list on drop, so the temporary folder can be deleted.
    struct ClearAccessList(std::path::PathBuf);

    impl Drop for ClearAccessList {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/bin/chmod")
                .arg("-N")
                .arg(&self.0)
                .status();
        }
    }

    #[test]
    fn make_cloud_storage_makes_the_folder_and_leaves_one_that_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CloudStorage");
        let _clear = ClearAccessList(path.clone());
        // Under a umask of 077 the folder comes out 0700 unless the helper sets the mode. This is the only test in this binary, so no other test sees the umask.
        let umask = unsafe { libc::umask(0o077) };
        super::make_cloud_storage(&path);
        unsafe { libc::umask(umask) };

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
        let once = access_list(&path);
        assert_eq!(once.trim(), "0: group:everyone deny delete");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        super::make_cloud_storage(&path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert_eq!(access_list(&path), once);
    }

    /// The lines `ls -led` prints after the one with the mode: one per access-list entry.
    fn access_list(path: &std::path::Path) -> String {
        let listed = std::process::Command::new("/bin/ls")
            .args(["-led"])
            .arg(path)
            .output()
            .unwrap();
        let listed = String::from_utf8_lossy(&listed.stdout);
        listed.lines().skip(1).collect::<Vec<_>>().join("\n")
    }
}
