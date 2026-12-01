# Mount helper (`marlin-mount`)

`marlin-mount` is the process that owns every native mount. It runs once per socket, apart from the app, so a mount outlives a hot reload, an app crash, and every window. A dev build runs a helper of its own: see [Running it](#running-it). The app tells it what to mount over a local socket.

On Linux and macOS it can mount a Google account, a saved SFTP server, or a saved SMB server: see [Providers](#providers), the [Linux mount adapter](mount-linux.md), and the [macOS mount adapter](mount-macos.md). The helper does not run on Windows (#375). The app starts the helper on the first command that sends it a request: see [The app side](#the-app-side). The window sends its first request once the user has a saved account: see [The window](#the-window). The app bundle holds the helper: see [Building and bundling](#building-and-bundling).

**Covers:** `src-tauri/crates/marlin-mount/`, `src-tauri/crates/marlin-mount-client/`, `src-tauri/src/mount_helper.rs`, `src/store/useMountStore.ts`, `src/components/MountState.tsx`, `src/components/UnsentFiles.tsx`, `src-tauri/build.rs`, `scripts/run-tauri.mjs`, `scripts/check-bundled-mount-helper.mjs`
**Checked against the code:** 2026-12-01

The design is in [decision 0001](decisions/0001-mount-architecture.md), choices 3 to 6. On macOS the mount folder, and on every OS the list of mount points, are [decision 0020](decisions/0020-macos-mounts-go-in-cloudstorage.md). The helper builds each mount on the [mount core](mount-core.md).

## The parts

| File           | Holds                                                                                                |
| -------------- | ---------------------------------------------------------------------------------------------------- |
| `main.rs`      | The binary: the flags, the default paths from `marlin-mount-client`, and the signals.                |
| `server.rs`    | The socket, the lock that allows one helper per socket, the connections, and the request dispatch.   |
| `mounts.rs`    | The mount table and its rules, the three traits that adapters and providers plug into, `MountError`. |
| `adapter.rs`   | `OsAdapter`, the mount adapter this OS has.                                                          |
| `providers.rs` | `LinkedProviders`, the storage providers the helper links.                                           |
| `log.rs`       | The log writer, and `redact`.                                                                        |

The wire types and the client are in a second crate, `marlin-mount-client`. The helper and the app both link it, so the app never links the helper's provider and adapter code.

| File            | Holds                                                                                                                                                                                                     |
| --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `protocol.rs`   | The wire types. The helper exports them again as `marlin_mount::protocol`.                                                                                                                                |
| `client.rs`     | `Client`, which connects to the helper or starts one, `shutdown`, and `ask_to_stop`. Unix only.                                                                                                           |
| `lib.rs`        | `default_socket`, `default_root`, `default_prefix`, `default_spool`, and `default_mount_points`: the helper's default paths, and the one definition of the socket path that the helper and the app share. |
| `mount_name.rs` | `build`, the mount name of an account.                                                                                                                                                                    |

`marlin-mount` and `Client` are Unix only. A Windows named pipe comes with the Windows adapter (#375). On Windows the commands that send a request fail with the message "Marlin cannot mount on this OS yet.", and `find_mount` answers `null`.

## Building and bundling

The helper ships inside the app as a Tauri `externalBin` (`bundle.externalBin` in `src-tauri/tauri.conf.json`). Tauri takes the file `src-tauri/binaries/marlin-mount-<target triple>` and puts it beside the app binary under the name `marlin-mount`.

| Build         | Where the helper lands                            |
| ------------- | ------------------------------------------------- |
| A dev build   | `src-tauri/target/debug/marlin-mount`             |
| A macOS app   | `Marlin.app/Contents/MacOS/marlin-mount`          |
| A Linux `deb` | `/usr/bin/marlin-mount`, beside `/usr/bin/marlin` |

- **`npm run tauri dev` and `npm run tauri build` build the helper.** `scripts/run-tauri.mjs` runs `cargo build -p marlin-mount` with the app's profile and target, then copies the result into `src-tauri/binaries/`. A release and the release dry run go through the same script, so the workflows have no build step for the helper.
- **The helper is built when the command starts, not while it runs.** After you change the helper's code, restart `npm run tauri dev`. A helper that is still running keeps its old code: see [The app side](#the-app-side).
- **Any other build gets an empty placeholder.** `tauri-build` fails when a listed helper file is missing. So `src-tauri/build.rs` writes an empty file for each helper that nothing built, `marlin-smb` included. `cargo check`, `cargo test`, and an editor then compile on a fresh clone. An app built that way has no helper: the app treats an empty file as a missing one, and a mount command fails with "Marlin's mount helper is missing".
- **`target/<profile>/marlin-mount` has two writers.** Cargo puts its own build of the helper there, and the app's build script copies the file from `src-tauri/binaries/` there. Cargo puts its copy back on every `cargo build -p marlin-mount` and `cargo test -p marlin-mount`, so the helper's tests run the current code.
- **macOS signing.** Tauri signs the helper inside the bundle with the app's identity, the hardened runtime, and the app's `src-tauri/Entitlements.plist`. So the helper already has `com.apple.security.cs.disable-library-validation`, which it needs to load macFUSE's library. With these entitlements a program signed ad hoc with the hardened runtime mounts, and with none macOS refuses to load the library. A build signed with the Developer ID certificate is not checked yet (#543). The helper needs none of the app's other entitlements. A file of its own is #544.
- **An SMB mount runs the `marlin-smb` beside the helper.** `marlin-smb` is the other `externalBin`, so a bundle and a dev build put it in the same folder as `marlin-mount`. The helper looks there and nowhere else, never in `PATH` ([decision 0006](decisions/0006-smb-mounts.md)). It looks at each mount, so a `marlin-smb` built after the helper started is found. A build with no `marlin-smb`, such as one for an Intel Mac, has an empty file there, and an SMB mount fails with -1005. In a dev build the file is the copy of `src-tauri/binaries/marlin-smb-<target triple>`, so run `npm run build:smb-sidecar` after you change `marlin-smb`.
- **CI checks the bundle.** `scripts/check-bundled-mount-helper.mjs` starts the helper from the built macOS app or from the built `deb`, and fails unless it answers `hello` and exits with status 0 after `shutdown`. On macOS it first runs `codesign --verify --deep --strict` on the app and checks that the helper has the hardened runtime. The release dry run runs it on every target, and so does a release: see [Release signing](release-signing.md).

Not checked: the `rpm` and the AppImage (#486), and a helper started by an installed release.

## Running it

`marlin-mount [--socket <path>] [--root <path>] [--prefix <text>] [--mount-points <file>] [--spool <path>]`

`--prefix` is the text before each mount's name in its folder's name: `Marlin-` on macOS, `MarlinDev-` in a dev build there, and empty on Linux.

`--root` needs `--mount-points`. A `--socket` other than the default also needs both `--root` and `--mount-points`. A `--prefix` must hold no `/`. Otherwise the helper prints the usage and exits with status 2. The helper makes `--root` and `--mount-points` absolute.

| Path             | A release build                                                                                                                                                   | A dev build                                                                           |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| The socket       | `marlin/mount.sock` under the runtime folder (`$XDG_RUNTIME_DIR` on Linux), or under the local data folder when there is none, as on macOS.                       | `marlin-dev/mount.sock` in the same folder                                            |
| A mount's folder | On macOS, `~/Library/CloudStorage/Marlin-<name>`. On Linux, `~/Marlin/<name>`.                                                                                    | On macOS, `~/Library/CloudStorage/MarlinDev-<name>`. On Linux, `~/Marlin Dev/<name>`. |
| The spool        | `marlin/spool` under the data folder: `~/Library/Application Support` on macOS, `$XDG_DATA_HOME` or `~/.local/share` on Linux. See [Unsent files](#unsent-files). | `marlin-dev/spool` in the same folder                                                 |
| The list         | `marlin/mount-points.json` beside the spool.                                                                                                                      | `marlin-dev/mount-points.json` beside the spool.                                      |

- **A dev build has a helper of its own.** A dev build is one with debug assertions: `npm run tauri dev`, `cargo test`, and `target/debug/marlin-mount` run by hand. Its own socket, spool, and mount-points file keep a developer's mounts apart from those of an installed Marlin. On macOS its mounts use the prefix `MarlinDev-`, so they never share a folder with an installed Marlin's `Marlin-` mounts (#541). On Linux a dev build's mount folder is `~/Marlin Dev`. The app and the helper it starts are built with one profile, so they agree on the paths. Saved accounts and sign-ins stay shared: they are the app's files, not the helper's. `default_socket`, `default_root`, `default_prefix`, `default_spool`, and `default_mount_points` in `marlin-mount-client` pick the paths.
- **The helper sweeps, reports, and removes only mount points on its list.** See [The mount folder](#the-mount-folder).
- **One helper per socket.** The default socket path gives each user one helper, and one more for dev builds. The helper takes a lock on `<socket>.lock` and holds it while it lives. A second helper that finds the lock taken logs that and exits with status 0. The OS drops the lock when a process dies, so a crashed helper never blocks the next one. The next one removes the socket file that was left. It removes nothing else: if the socket path holds any other kind of file, the helper fails to start and leaves the file alone.
- **Starting.** Before it takes a request, the helper clears what a killed helper left at the mount points on its list: see [Dead mounts](#dead-mounts). A client can connect during that sweep, and its `hello` is answered when the sweep is done.
- **Open to that user only.** The socket file and the lock file have mode 0600, and the helper drops a connection from any other user ID.
- **Stopping.** A `shutdown` request unmounts everything, and each unmount waits for its uploads. The unmounts run together. The helper then removes the socket file and exits with status 0. If an unmount fails, it returns -1007 and the helper keeps running. `SIGTERM` and `SIGINT` stop every upload wait at once, unmount what they can, remove the socket file, and exit with status 0 even if an unmount failed. The spool keeps what was still uploading, for the next start.
- **Replacing a helper.** After a `shutdown` response, wait for the helper to close the connection before you start another one. The lock is free by then. A helper started earlier finds the lock taken and exits with status 0.
- **A socket file can outlive a killed helper.** If a connect is refused, start the helper and retry the connect until it succeeds.

## The protocol

JSON-RPC 2.0, one JSON object per line, the same framing as `marlin-smb`. Field names are camelCase. A request line may be at most 64 KiB. A longer one, or one that is not UTF-8, closes the connection. Responses and notifications can be longer: an `unsent` list of many files is.

A request is `{jsonrpc, id, method, params?}`. The `id` must be an unsigned integer. A line that does not parse is answered with id 0, so start at 1.

| Method          | Params                                  | Result                                                                                                                                                  |
| --------------- | --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `hello`         | `{protocol}`                            | `{protocol, version}`: the helper's protocol number and version.                                                                                        |
| `mount`         | `{provider, account, name}`             | The mount's status, once the mount is up. A failed mount is an error.                                                                                   |
| `unmount`       | `{provider, account}`                   | `null`. An account with no mount is a success.                                                                                                          |
| `list`          | none                                    | Every mount's status, sorted by name.                                                                                                                   |
| `status`        | `{provider, account}`                   | One mount's status, or `null`.                                                                                                                          |
| `shutdown`      | none                                    | `null`, then the helper exits.                                                                                                                          |
| `deadMounts`    | none                                    | Every [dead mount](#dead-mounts) on the helper's list right now, as `{name, mountPoint}`, sorted by name. `name` is the mount name, without the prefix. |
| `unsent`        | `{provider, account}`                   | The mount's [unsent files](#unsent-files), or `null` when the mount takes no writes.                                                                    |
| `retryUnsent`   | `{provider, account, mountId, node}`    | `null`. Sends one failed or refused file now.                                                                                                           |
| `discardUnsent` | `{provider, account, mountId, node}`    | `null`. Drops one file's unsent bytes.                                                                                                                  |
| `locate`        | `{provider, account, ref}`              | The mount-relative path, or `null` when the account has the item but the mount shows it in no folder.                                                   |
| `identify`      | `{provider, account, path}`             | `{item: "remote", ref?}` or `{item: "new"}`.                                                                                                            |
| `refresh`       | `{provider, account}`                   | `null`.                                                                                                                                                 |
| `thumbnail`     | `{provider, account, path, size, file}` | `{thumbnail: "written", dimensions?}`, `{thumbnail: "no-picture"}`, or `{thumbnail: "not-eligible"}`: see [Thumbnails](#thumbnails).                    |
| `copy`          | `{provider, account, from, to}`         | `{copy: "copied", path}` or `{copy: "not-eligible"}`: see [Copies](#copies).                                                                            |

A mount-relative path is the names the mount shows, escaped, with their ` (2)` suffixes, joined with `/`. The empty path is the top of the mount. `locate`, `identify`, `thumbnail`, and `copy` read the core's listings while those listings are fresh. `locate` asks for a new listing of a folder once when the held listing does not have the item. Those calls count toward the mount's health, like any other provider call. A provider without public IDs answers `identify` with no `ref`.

A status is `{provider, account, name, mountPoint, state, error?, readOnly?}`. `error` is `{code, message}` and is there only when the state is `failed`. `readOnly` is there only when the mount takes no writes: see [Unsent files](#unsent-files).

The helper also sends notifications. `{jsonrpc, method: "mountChanged", params: <status>}` is one for every state change of every mount. `{jsonrpc, method: "unsentChanged", params: <unsent files>}` is one when a mount's unsent files change.

What a client must know:

- **Requests on one connection run at the same time.** Responses come back in any order, mixed with notifications. Wait for a response before you send a request that depends on it: a `mount` and an `unmount` of one account sent back to back can run in either order.
- **Notifications start after the `hello` response and are not replayed.** Call `list` after `hello`, then `unsent` for each mount. A client that falls 64 notifications behind loses the oldest ones, and those two calls are how it catches up. Drop every unsent list and its `mountId` when the connection closes. The notifications a client does get arrive in the order the changes happened.
- **A failed `mount` answers with an error, not a status.** The codes -1001, -1002, and -1009 are refusals: they make no entry, keep an entry that is already there, and send no notification. Any other failure leaves a `failed` entry, which keeps its name until the next attempt or an `unmount`.

**Version rules.** The protocol number is 12 (`PROTOCOL_VERSION` in `marlin-mount-client/src/protocol.rs`).

- The first request on a connection must be `hello`. The helper answers it before it reads anything else.
- A `hello` with a valid `protocol` succeeds whatever the number is, and returns the helper's own number.
- If the client's number differs, that connection may only send `shutdown`, and it gets no notifications. This is how a newer app replaces an older helper.

**Error codes.**

| Code   | Meaning                                                                                                                                               |
| ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| -32700 | The line is not a request.                                                                                                                            |
| -32601 | Unknown method.                                                                                                                                       |
| -32602 | Wrong params.                                                                                                                                         |
| -1001  | The mount name is not one plain folder name.                                                                                                          |
| -1002  | Another account's mount has this name, ignoring letter case.                                                                                          |
| -1003  | A mount point on the helper's list is a folder that holds something. The message names the mount point.                                               |
| -1004  | Unknown provider.                                                                                                                                     |
| -1005  | The provider could not open the account, or a call to the remote failed with this text.                                                               |
| -1006  | The adapter could not mount.                                                                                                                          |
| -1007  | The adapter could not unmount.                                                                                                                        |
| -1008  | A folder could not be made or read, the list of mount points could not be read, used, or written, or a `thumbnail` file could not be made or written. |
| -1009  | The helper is shutting down and takes no new mount.                                                                                                   |
| -1010  | `hello` must come first.                                                                                                                              |
| -1011  | The protocol versions differ, and the request was not a `shutdown`.                                                                                   |
| -1012  | A dead mount is at the mount point, and the helper could not clear it.                                                                                |
| -1013  | A call to the remote said the sign-in is gone. The user must sign in again.                                                                           |
| -1014  | A call to the remote got no answer, or none in time. Try again later.                                                                                 |
| -1015  | That file has no unsent bytes in this mount, or the `mountId` is not this mount's.                                                                    |
| -1016  | A discard waited too long for the mount's other changes. Try again.                                                                                   |
| -1017  | A file or a symbolic link is at the mount point, or a folder there that the helper did not list holds something. The message names the mount point.   |
| -1018  | The account has no mount that is up: none, or one that is starting, unmounting, or failed.                                                            |
| -1019  | The mount shows no item at that path, or the account has no item with that ID.                                                                        |
| -1020  | An item already has the name a `copy` would give its copy.                                                                                            |
| -1021  | A `copy` failed, and the helper could not remove all that the copy made. The message says why the copy failed.                                        |

`locate`, `identify`, `refresh`, `thumbnail`, and `copy` answer -1018 when the account's mount is not up. A `locate`, `identify`, or `thumbnail` whose call fails uses four more codes. `NotFound`, `NotAFolder`, and `AccessDenied` are -1019. `SignInNeeded` is -1013, and `Offline` or `TimedOut` is -1014, as for a first call. Any other error is -1005 with the error's own text: a provider without public IDs answers `locate` with "not supported".

The protocol has no `health` request. A helper that answers `hello` is alive, and a machine that cannot mount says why in the error of a `mount`.

## Refresh and the kernel's cache

`refresh` drops the core's listings and makes its stored attributes and free space stale. The kernel keeps no listing, so the next listing of a folder shows the remote at once. The kernel keeps a name and its attributes for 1 second (`TTL` in `src-tauri/crates/marlin-fuse/src/lib.rs`), so a file's new size or time can show up to 1 second later, on Linux and macOS. On Linux, bytes kept across opens are dropped once the new size or time shows ([Linux mount adapter](mount-linux.md)). The kernel test `a_refresh_shows_a_remote_change_at_once` checks a new file in the next listing, and a file's new size and bytes. It passed on 2026-11-24 on Linux, in a Debian 12 container, and on macOS 27.2 with macFUSE 5.5.0.

## Thumbnails

`thumbnail` hands over the remote's own picture of a file, so the app can draw the file in its grid without reading the file's bytes through the mount. A folder of photos would otherwise download every photo whole. Only the Google Drive provider makes pictures ([Google Drive mount provider](mount-gdrive.md#thumbnails)), and the app asks only about a file in a Google Drive mount ([Thumbnails](thumbnails.md#files-in-a-google-drive-mount)).

**The picture never crosses the socket** ([decision 0001](decisions/0001-mount-architecture.md), choice 4: no file contents on it). The app names a file in the request, and the helper writes the picture there. The answer only says what happened.

| Answer                                | Meaning                                                                                                                                                                                                            |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `{thumbnail: "written", dimensions?}` | The helper made the file and wrote the picture into it. `dimensions` is `{width, height}` of the file itself, never of the picture. It is there when the remote knows it: Drive knows it for an image and a video. |
| `{thumbnail: "no-picture"}`           | The remote has no picture of the item. A folder never has one.                                                                                                                                                     |
| `{thumbnail: "not-eligible"}`         | The remote does not have the file's current bytes, so its picture would show old bytes.                                                                                                                            |

`path` is read as for `identify`. `size` is the longer side the caller asks for, in pixels. The remote may send another size, and the app resizes the picture anyway.

**The file.** `file` must be an absolute path, or the request fails with -32602. The helper makes a new file there with mode 0600 and writes the picture into it. The helper makes the file only when the provider gave a picture, and then never replaces or follows what is at that path: a path that exists fails with -1008, and the helper leaves it as it was. `no-picture` and `not-eligible` leave the path untouched. `written` means the helper made the file and finished writing the picture, and the file is then the caller's to delete. When the write fails after the helper made the file, it removes the file and answers -1008. The app puts it in a private temp folder of its own and deletes the folder when it is done, or when it stops waiting for the answer.

**When the remote is asked.** Only when the remote has the file's current bytes: this is the eligibility rule of [decision 0009](decisions/0009-window-on-mount-paths.md), choice 7, and `not-eligible` is its answer. A file with unsent bytes has old bytes on the remote ([decision 0005](decisions/0005-mount-writes.md)). These answer without asking the provider for a picture. Reading the path can still list a folder, as `identify` does.

- A folder answers `no-picture`.
- A file only in the spool, a file with bytes in the spool, and a file whose bytes a write is fetching answer `not-eligible`.

The picture shows the bytes the remote had when the helper asked. A file can change while the helper waits for the remote. So a caller that keys the picture by the file's size and time reads them before it asks, as the app's thumbnail cache does. Then a picture of old bytes is kept under the old size and time, which no later request asks for.

The provider call counts toward the mount's [health](#health), and it has the time limit of any call. Its errors are those of `identify`: see [The protocol](#the-protocol).

## Copies

`copy` copies an item inside one mount with the remote's own copy. No bytes pass through this computer, and on Google Drive the copy of a Google Doc is a Google Doc ([Google Drive mount provider](mount-gdrive.md#copies)). Only the Google Drive provider copies. A copy between two mounts or two accounts is a filesystem copy: the request names one account.

`from` and `to` are read as for `identify`, and `to` ends with the copy's name. An empty `to`, one that ends with `/`, and an empty `from` fail with -32602: the top of the mount holds every `to`. Once the provider, the mount, the folder of `to`, and the name may take the copy (see below), the name must be free. An item that has it fails the request with -1020 before anything of `from` is listed, and nothing changes: the app picks a free name first, as for every paste, and Replace copies to a free name and then swaps the two (#679).

| Answer                   | Meaning                                                                                                |
| ------------------------ | ------------------------------------------------------------------------------------------------------ |
| `{copy: "copied", path}` | The remote made the copy, and the mount lists it at once. `path` is where the mount shows it.          |
| `{copy: "not-eligible"}` | The copy may not use the remote's copy, and nothing changed. The caller copies through the filesystem. |

**When a copy is not eligible.** The core decides it in one place, before anything changes: this is the rule of [decision 0009](decisions/0009-window-on-mount-paths.md), choice 7, and [Mount core](mount-core.md#rules-the-core-keeps) ("A copy on the remote") has the details.

- The provider has no copy, or the mount takes no writes.
- The copy's name stays on this computer, such as a `._name` file on macOS.
- The folder of `to` takes no new file under that name: a read-only folder, a folder the remote says no for ([decision 0014](decisions/0014-the-core-asks-once-whether-a-folder-takes-new-files.md)), or a place the provider refuses, such as `Shared drives`.
- A file to copy, at any depth inside a folder, is only in the spool, has bytes in the spool, or has bytes a write is fetching. The remote's copy would hold old bytes or none.
- A link, at any depth inside a folder. The provider has no copy of a link ([decision 0018](decisions/0018-a-mount-shows-a-link-as-a-link.md)).

The helper checks `to` first, so a copy that may not go there, or onto a taken name, answers before it lists anything of `from`.

A new file inside a copied folder whose name stays on this computer, such as `.DS_Store`, is left out of the copy. It does not make the folder not eligible.

**A folder** copies as a new folder, then each item inside it, one at a time. The request has no time limit of its own: each provider call has the call limit.

**A copy that fails removes what it made before it answers, and the caller removes nothing** (#795). Only the copy knows which items are its own: another program can put an item at `to` while the copy runs, and Google Drive takes two items with one name. So the copy removes each item it made by its ID, newest first, so that a folder goes after what it holds. An item that is already gone counts as removed. A folder that holds an item the copy did not make stays, with the folders above it, and so does a file edited through the mount since the copy made it, whose new bytes only this computer holds. Any other failed removal stops the removing, because the rest would most likely fail the same way or each wait out the call limit. In each of these cases the answer is -1021. A make call that got no answer gives the copy no ID, so an item the remote made in that call stays: inside a folder the copy made, it keeps that folder, and the answer is -1021; as the top item, the answer is the copy's own error.

**A copy runs to its end.** Nothing cancels it: it goes on when its client has gone, and when the mount is unmounted meanwhile, through the remote. A copy that fails removes what it made even when no client hears the answer. Only an exit of the helper stops it partway, and then the items it made can stay.

**A Google Drive link file** copies only under a name that keeps its ending, as for a rename: `Notes copy.document.html`, not `Notes copy.html`. Any other name fails with -1005 "not supported" and changes nothing. It is not "not eligible": a filesystem copy would turn the Google Doc into a plain web page.

**Errors.** -1018 when the mount is not up. -1019 when `from` or the folder of `to` is not in the mount, when a path goes through a file, or when an item to copy is gone partway. -1020 when `to` is taken. -1021 when the copy failed and the helper could not remove all it made, with the copy's own error as the message. A provider call that fails answers as a first call does: -1013, -1014, or -1005 with the error's text. So a file the account may not copy is -1005 "access denied". The calls count toward the mount's [health](#health).

## The app side

The app talks to the helper through `Client` in `marlin-mount-client`. `src-tauri/src/mount_helper.rs` keeps one `Client` for the app process and puts eleven commands over it. A twelfth, `find_mount`, reads the app's mount table and sends nothing.

| Command               | Helper request  | Returns                  |
| --------------------- | --------------- | ------------------------ |
| `list_mounts`         | `list`          | `MountStatus[]`          |
| `get_mount_status`    | `status`        | `MountStatus`, or `null` |
| `mount_account`       | `mount`         | `MountStatus`            |
| `unmount_account`     | `unmount`       | nothing                  |
| `list_dead_mounts`    | `deadMounts`    | `DeadMount[]`            |
| `list_unsent_files`   | `unsent`        | `UnsentFiles`, or `null` |
| `retry_unsent_file`   | `retryUnsent`   | nothing                  |
| `discard_unsent_file` | `discardUnsent` | nothing                  |
| `locate_in_mount`     | `locate`        | `string`, or `null`      |
| `identify_in_mount`   | `identify`      | `IdentifiedItem`         |
| `refresh_mount`       | `refresh`       | nothing                  |
| `find_mount`          | none            | `MountedPath`, or `null` |

**The mount table.** The app lists the mounts when it connects, then keeps the latest status of each: from every answer to `list_mounts`, `get_mount_status`, and `mount_account`, and from every `mount-changed`. An answer can arrive after a newer notification, so an answer never replaces what a notification that arrived after the request said. The table is emptied on `mount-helper-closed`. `MountTable::holding` gives the mount that holds a path, and the path inside it. Only a mount that is up holds a path, and a path with `..` in it is in no mount, because the path is never resolved on the disk. `find_mount` is that function for the frontend. Move to Trash (`trash_paths` in `commands.rs`) also reads it to word its question for a Google Drive mount. The paste reads it through `holding_on_disk`, for copies inside one mount and for link files in a Drive mount: when the path as given is in no mount, that function resolves the folder that holds it on the disk and asks the table again. None of them starts a helper. So before the first command that sends a request, the table is empty, and `find_mount` answers `null` even for a mount that is up, as after an app restart. A caller that needs the answer at launch calls `list_mounts` first.

**Thumbnails.** The thumbnail service sends `thumbnail` too, through `remote_thumbnail` in `mount_helper.rs`, which is not a command. It asks only about a path that the mount table puts in a Google Drive mount, and only over a connection that is open. It never starts a helper. While a command starts one, the mount table is empty, so the generators read the file. At the end of a connect, it waits a moment while the command lists the mounts. See [Thumbnails](thumbnails.md#files-in-a-google-drive-mount).

**Copies.** The paste sends `copy` through `copy_in_mount` in `mount_helper.rs`, which is not a command. It asks only when the mount table puts both paths in one mount that is up, over a connection that is open, and never starts a helper. See [Architecture](architecture.md) for what the paste does with each answer.

**Addresses.** `src-tauri/src/mount_address.rs` sends `locate` and `identify` through `ask` in `mount_helper.rs`, which is not a command. It asks only about a mount the table holds up, over the open connection, and never starts a helper. Its three commands are in [Location providers](location-providers.md#addresses-and-mount-paths).

`mount_account` takes `{provider, account, name, automatic}` and `unmount_account` takes `{provider, account}`. `locate_in_mount` takes `{provider, account, reference}`: the helper's `ref` is `reference` in the command, because `ref` is a Rust keyword. The other three take the helper's own names: `identify_in_mount` `{provider, account, path}`, `refresh_mount` `{provider, account}`, and `find_mount` `{path}`.

**A mount that went away waits for the user.** An automatic `mount_account` answers the status the app's mount table holds for the account, in any state, and sends nothing. Only an account the table does not hold is mounted. A mount the app saw go away since the helper started stays `unmounted`: an eject in Marlin, in Finder or a file manager, or in another Marlin. A mount the user asks for goes ahead. Removing the account forgets its mount (`forget_mount`), so it mounts by itself when it is added again. A new helper empties the table, so the saved accounts mount again then, and so does the next launch.

The types are in `src/types/index.ts`. A failed command rejects with a `MountCommandError`, `{code?, message}`. `code` is one of the helper's [error codes](#the-protocol), and it is missing when the failure was not an answer from the helper: a missing binary, a helper that would not start, a lost connection.

| Event                 | Payload       | Sent when                           |
| --------------------- | ------------- | ----------------------------------- |
| `mount-changed`       | `MountStatus` | The helper sends `mountChanged`.    |
| `unsent-changed`      | `UnsentFiles` | The helper sends `unsentChanged`.   |
| `mount-helper-closed` | none          | The connection to the helper ended. |

**What the frontend must do.** Call `list_mounts` once before it trusts any event, and again after `mount-helper-closed`: notifications are not replayed, and after a lost connection every mount's state is unknown. Then call `list_unsent_files` for each mount: `unsent-changed` comes only when a list changes, so a list that stays the same is never sent again. After `mount-helper-closed`, drop every unsent list and its `mountId`. The app connects only when a command runs, so no event arrives before the first command.

**A helper that is finishing its uploads.** After a quit, the helper stays until its uploads end. An app opened in that time reaches the same helper. `list_mounts` shows its mounts as `unmounting`, and `list_unsent_files` shows what is left. An automatic `mount_account` of such a mount answers that status and sends nothing, and the helper refuses every `mount` it gets with -1009. -1009 can be retried: the window sends an automatic mount again every 3 seconds while the connection lasts. A shutdown whose unmount failed takes mounts again, and the helper stays. An app that was connected then holds each mount the shutdown took down as `unmounted`, and that mount waits for the user. After `mount-helper-closed`, refresh as above and mount again: that starts a new helper.

**Starting the helper.** The first command that sends a request connects to the socket. The app starts a helper only when the socket file is missing or refuses the connection. Any other error, such as no permission on the socket's folder, is reported and starts nothing.

- The binary is the file `marlin-mount` in the folder of the app binary, and nowhere else. [Building and bundling](#building-and-bundling) says how it gets there. When the file is missing or empty, the command fails with "Marlin's mount helper is missing", and the rest of the app works.
- The helper is detached: it runs in its own process group, with no pipe to the app. A Ctrl+C in the terminal that runs `npm run tauri dev` does not reach it, and it keeps running when the app is killed or rebuilt.
- The command line holds `--socket` and the socket path, and nothing else.
- The app waits up to 10 seconds for the new helper to take a connection, and up to 30 seconds for the answer to `hello`, which comes after the helper's sweep.
- Two commands at once start one helper: the app holds a lock while it connects. A window or a webview reload reuses the connection. An app that was restarted finds the running helper through the socket.

**A helper with another protocol version.** The app sends it `shutdown`, waits for it to close the connection (a helper with uploads to finish closes it only after they end, so the first command waits that long), starts the helper beside the app, and connects again. It does this once. If the old helper cannot unmount, it keeps running and the command fails with the helper's reason. If the helper beside the app also speaks another version, the command fails and says both numbers. In a dev build that means `target/debug/marlin-mount` is stale: restart `npm run tauri dev`, which builds it again.

**A helper with the same protocol version is reused, whatever its build.** A helper left by a killed dev app keeps running its old code after the helper is built again. Quit Marlin from its menu, or stop the `marlin-mount` process, to load the new build.

**When the user quits.** The app handles Tauri's `RunEvent::Exit`: it connects to the socket and sends `shutdown`. It never starts a helper to do this.

- A window that closes while others stay open is not a quit. A killed app gets no `Exit` event, and neither does a rebuild under `npm run tauri dev`, so the helper outlives both.
- The app waits for the answer to `hello`, sends `shutdown` with `ask_to_stop`, and quits. It does not wait for the answer, which comes only after the uploads end. The helper reads a request sent before the connection closed, and finishes its uploads and unmounts, then exits, even when the app has gone. The app gives the helper 5 seconds to answer `hello`. A dev build logs a failure. A release build has no logger.
- The app tells the user nothing at quit. It has no window left. #377 shows unsent files before a quit.
- **If an unmount fails at quit, the app quits anyway and shows nothing.** The helper keeps running and keeps serving that mount, because a program still has a file open in it. The next start of Marlin finds that helper and uses it.
- **Limit: two Marlin processes on one socket share one helper.** When one of them quits, it stops the helper under the other (#508). A dev build and an installed Marlin have a socket each.

### The window

`src/store/useMountStore.ts` follows the helper for each main window, by the rules above. Each Google account with a mount name shows its mount's state in `src/components/MountState.tsx`. The service account has none. `src/components/UnsentFiles.tsx` shows each row's unsent files.

- **When it first lists.** The sidebar tells the store whether the user has a saved account: a Google account, an SMB server, or an SFTP server. With none, the window only listens for the three events. It sends no command, so it starts no helper. With one, it calls `list_mounts`, which starts the helper, then `list_unsent_files` for each mount that is not `starting`, `failed`, or `unmounted`. An event comes only over an open connection, so an event before the first list makes the window list then, which starts nothing.
- **Saved accounts mount by themselves.** After each list that answers and when the saved Google accounts change, the window asks, with `automatic`, for each saved Google account whose status is missing or `unmounted` ([decision 0009](decisions/0009-window-on-mount-paths.md), choice 4). The app's mount table decides. `mountErrors` holds an account's last failed request until a status for it arrives, so when the window holds both, the error is newer. An automatic -1009 starts one 3-second timer that asks again. A user's -1009 starts no timer; the next automatic pass can ask for that account again. After `mount-helper-closed` the failures are forgotten, a mount request that is still out is dropped, and the relist asks again. Disconnect waits for a list and a mount that are out, then unmounts when the window holds a mount for the account. A failed unmount keeps the account. Every window reloads its Google accounts on `google-accounts:changed`. Saved SFTP and SMB servers do not mount by themselves (#692, #695).
- **A saved account starts the helper even when it cannot be mounted,** as on an Intel Mac whose only saved account is an SMB server. That build offers no SMB mount ([decision 0006](decisions/0006-smb-mounts.md), choice 7).
- **What it keeps.** Each mount's latest status and its unsent list, by provider and account. An answer never replaces what a notice that arrived after the request said, as in the app's mount table. A `list_mounts` answer drops a mount it leaves out, with its unsent list. A mount that turns `starting`, `failed`, or `unmounted` loses its unsent list at once, because that list's `mountId` is gone. In any other state the window asks for the mount's list again, so a mount that comes up shows its files.
- **After `mount-helper-closed`** it drops every mount, its unsent list, and the mount failures, and lists again, which can start a new helper, while the user has a saved account. A list that fails is tried again too. The first wait is 1 second, and each later one doubles, up to a minute, so a helper that will not start, or keeps closing, is not started over and over. After a helper that stayed up for more than a minute closes, the wait is 1 second again. On Windows every command fails at once and starts nothing (#375), so the tries cost nothing there.
- **The mark.** A sidebar row whose mount has unsent files shows how many, unplaced files included. The mark is an upload cloud, or a yellow warning when a file failed, was refused, or is unplaced. The rows of SFTP and SMB servers get it too, by the account names in [Providers](#providers).
- **The list.** Clicking the mark opens a popover beside the sidebar, like the status popover of Finder's iCloud Drive row. Each file shows its name, size, folder, and state, with progress while it uploads and the error when it failed or was refused. The folder comes from `path` and is missing when the helper does not know it. Clicking the folder opens it in the window and selects the file. A failed or refused file has Retry and Discard. Discard asks first, because it drops the user's change for good. The question names the folder when the helper knows it. A file with no `path` whose name another file in the list shares has Discard turned off, because the user cannot tell the two apart. Unplaced files show their paths. When nothing is left, the list says no files are waiting. When the list is not known, as after `mount-helper-closed`, it says so. After Retry or Discard, the window lists the mount's files again. On -1015 it says the list changed and shows the helper's newer list. On -1016 it says to try again. The popover stays inside the window, scrolls when it is too tall, and closes on Escape, a click outside it, or a change of the window's size.
- **The row's mark.** Each Google row shows its mount's state (`src/components/MountState.tsx`, `rowView`). `mountPhase` in the store decides up, down, or moving for the row, the click, and `afterSignIn`. A request error is newer than the status when the row holds both. The helper's text shows as it comes: the -1006 text names the fix, and on Windows the row shows "Marlin cannot mount on this OS yet." A click on a warning or a failed mark opens a dialog with its text. A failed mark's dialog ends with "Click the account to try again." Eject shows without a hover.

  | What the row holds    | The row shows                                                                                                     | Eject | A click mounts |
  | --------------------- | ----------------------------------------------------------------------------------------------------------------- | ----- | -------------- |
  | A request error -1013 | Sign in                                                                                                           | no    | yes            |
  | A request error -1009 | A busy mark: "Marlin is finishing uploads from before. The account mounts when they end."                         | no    | yes            |
  | Another request error | A failed mark with its text                                                                                       | no    | yes            |
  | `starting`            | A busy mark: "Mounting…"                                                                                          | no    | no             |
  | `unmounting`          | A busy mark: "Waiting for N files to upload" while files wait or upload, else "Unmounting…"                       | no    | no             |
  | `mounted`             | Nothing                                                                                                           | yes   | no             |
  | `degraded`            | A warning: "Some requests to Google Drive are failing. Try opening a folder on the mount again."                  | yes   | no             |
  | `offline`             | A warning: "Google Drive cannot be reached. Check your connection, then try opening a folder on the mount again." | yes   | no             |
  | `auth-required`       | Sign in                                                                                                           | yes   | no             |
  | `failed` with -1013   | Sign in                                                                                                           | no    | yes            |
  | `failed`              | A failed mark with the status text, or "The mount failed."                                                        | no    | yes            |
  | `unmounted`           | Nothing                                                                                                           | no    | yes            |
  | No status             | Nothing, or a failed mark with the list error when the last list failed                                           | no    | yes            |

- **Sign in** opens the browser for the account. Signing in again to a saved account, from the row or from a folder's dialog, runs `afterSignIn` when the account Google returns is the one the sign-in asked for, or when the sign-in asked for none (Add Google Account…). A mount that is up is refreshed and `My Drive` read; a mount that failed is mounted again (by `mountFailure`); one that is on its way, or that the user ejected while the browser was open, is left alone. A newly added account mounts when the window gets the new account list.
- **A click on the row** opens the account's `gdrive://` folder, and mounts the account when the table above says so. A click that comes while a request is out waits for it, then sends its own, because the app may answer an automatic request from its table. Two clicks send two mounts, one after the other. Eject and Disconnect wait for that click's mount too.

## Mounts

A mount is keyed by provider and account. Its mount point is the mount folder, the prefix, and `name`.

### The mount folder

The helper keeps a list of the mount points it made ([decision 0020](decisions/0020-macos-mounts-go-in-cloudstorage.md)). The list is `mount-points.json` in the helper's data folder, beside the spool: `marlin/mount-points.json` in a release build, and `marlin-dev/mount-points.json` in a dev build. The sweep, `deadMounts`, and every removal touch only paths on that list.

On macOS the mount folder is `~/Library/CloudStorage`. A mount's folder is `Marlin-<name>`, or `MarlinDev-<name>` in a dev build, so a dev build's mounts never mix with an installed Marlin's (#541). When that folder is missing and the helper was started with no `--root`, the helper makes it once it has taken its socket. It sets the mode to 0755, because a umask can narrow the mode the create asked for, then runs `chmod +a` to add the access list `group:everyone deny delete`. That is the mode and the access list macOS gives `~/Library/CloudStorage`. A failure logs `helper.mount_folder_acl`. The message is `chmod`'s trimmed stderr, its exit status when stderr is empty, the spawn error, or the error from making the folder or setting the mode. A folder that is already there is left as it is. A `mount` also makes a missing mount folder, without the access list. The helper's test build does not add the access list: its home folder is a temporary one the test deletes. On Linux a mount's folder is `~/Marlin/<name>`, or `~/Marlin Dev/<name>` in a dev build. What Finder shows for a mount in `~/Library/CloudStorage` is not checked yet.

- The helper adds a mount point to the list before it makes the folder. A helper that dies in between leaves a listed path, and the sweep drops it.
- An empty folder at the mount point goes on the list, even when the helper did not make it. It holds nothing to lose.
- A file or a link at the mount point fails the `mount` with -1017, whether or not the list names it, and stays as it was. The message names the mount point.
- A folder that holds something fails with -1003 when the list names it, and with -1017 when it does not. It stays as it was. The -1003 message names the mount point. The helper checks this after the provider's [first call](#providers), so a provider error (-1004, -1005, -1013, -1014) comes first.
- The sweep drops a listed path that is now a file or a link, and changes nothing on disk.
- A missing list is empty. A list that cannot be read, does not parse, or names a path that is not a folder in the mount folder with the prefix is left as it is. The sweep then touches nothing and logs `helper.mount_points_unreadable`, and a `mount` fails with -1008, with a message that names the file to remove.
- The helper writes the list to a temporary file and syncs it to disk before it renames it over the list, so the list is never a part-written file.
- The sweep and an unmount remove a listed mount point only when it is an empty folder. A list that loses a path while a mount is up keeps that mount's folder after the unmount. A lost list leaves empty mount folders behind and never removes a folder the helper did not make. The next mount of that name takes its empty folder again.

**The caller sends the name.** Decision 0001 says a mount's name is built once and stored with the account. So the helper checks the name and never invents one. The app builds it with `mount_name::build` in `marlin-mount-client` when an account is added, and for each stored account that has none.

The name follows these rules:

- It starts with the provider, a hyphen, and the account, for example `gdrive-ana@example.com`.
- A character a folder name cannot hold becomes `_`. That is a control character, and `<` `>` `:` `"` `/` `\` `|` `?` `*`.
- It is at most 245 bytes, cut on a character boundary. 255 bytes is the longest folder name every OS takes, and a macOS mount's folder adds a prefix of up to 10 bytes (`MarlinDev-`), so a stored name stays valid on every OS and in both builds.
- A `.` or a space at the end becomes `_`.
- A name that matches another account's stored name, ignoring letter case, gets `-2`, then `-3`, and so on. The helper compares names the same way. Neither sees two names that differ only by Unicode form as one name (#542).
- The result is a valid folder name on Linux, macOS, and Windows, because the accounts file can move between machines.
- The app stores the name and never builds it again.

| State           | Meaning                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------- |
| `starting`      | The helper is opening the account and mounting.                                                      |
| `mounted`       | The OS shows the mount, and the remote answers its calls.                                            |
| `degraded`      | The mount is up, but calls to the remote time out or fail with an error the provider could not name. |
| `auth-required` | The mount is up, but the remote needs the user to sign in again.                                     |
| `offline`       | The mount is up, but the remote cannot be reached.                                                   |
| `unmounting`    | The adapter is unmounting.                                                                           |
| `failed`        | The mount attempt failed. The status keeps the error until the next attempt.                         |
| `unmounted`     | Only in the last `mountChanged` for a mount. The mount is no longer in `list`.                       |

Rules the table keeps:

- **One operation per mount at a time.** A mount or unmount first takes a lock that belongs to the provider and account. Operations on different mounts run together.
- **Mounting twice is safe.** A mount request for an account that is already mounted returns its status, and the adapter is not called again. A live mount keeps its name, whatever name the new request asks for.
- **A failed mount can be retried.** The next `mount` tries again. An `unmount` removes the failed entry.
- **Unmounting twice is safe.**
- **A mount unmounted outside Marlin leaves the table.** When the adapter reports that the mount's session ended, the helper unmounts the account as if the app had asked: it sends `unmounting`, removes the mount point if it is empty, waits for uploads as any unmount does, and sends `unmounted`. The next `mount` mounts again. A `mount` that comes before that finds the session ended, takes the mount down first, and then mounts. How a user unmounts outside Marlin, and when the session ends, is in [Linux](mount-linux.md#unmounting) and [macOS](mount-macos.md#unmounting).
- **An unmount waits until no file is waiting or uploading.** A failed file does not hold it: it waits for its retry. A refused file does not hold it: no try comes by itself. An open file does not hold it: nothing can close one after the unmount. There is no fixed time limit. An upload that stops moving fails after the core's stall time.
- **The last `unsentChanged` before `unmounted` lists what stays in the spool.** An unmount never deletes spooled bytes. The next mount of the account that takes writes uploads them, except unplaced files, which stay on the disk for the user.
- **A failed unmount keeps the mount.** The mount comes back with its current health, and the request gets the error. Uploads keep running.
- **An operation finishes even when its client has gone.**
- **The helper never mounts over anything.** A file or a link at the mount point fails with -1017, listed or not. A folder that holds something fails with -1003 when it is listed, and with -1017 when it is not. An empty folder is taken either way. The one thing the helper clears first is a [dead mount](#dead-mounts) at the mount point, whoever made it: it serves nothing, so clearing it loses nothing. This guards the user's files against a mistake. It is not a defense against another process of the same user.
- **Folders.** The helper opens the account and makes [the first call](#providers) before a `mount` makes any folder, so a mount the provider refuses leaves nothing behind. It adds the mount point to its list, then makes the folder with mode 0700. It removes a listed empty folder after an unmount and after a failed mount. It removes nothing the list does not hold: see [The mount folder](#the-mount-folder).
- **Shutdown.** From the moment a shutdown starts, a new `mount` gets -1009. The unmounts run together, and each one waits for its uploads. The helper stays until they end, even after the app quit. If any unmount fails, `shutdown` returns -1007, the helper keeps running, and it takes mounts again: a mount that is still served must not lose its helper. The mounts that did unmount stay unmounted, so call `list`. A signal is different. It is an order to exit, so every unmount stops waiting for uploads at once. The spool keeps the rest for the next start. The helper then unmounts what it can and exits anyway. As it exits, it drops each mount it could not unmount, and the adapter removes that mount by force: a forced unmount on macOS, a lazy detach on Linux. If that fails too, the mount is left dead, and the next helper clears it when it starts: see [Dead mounts](#dead-mounts). See [macOS mount adapter](mount-macos.md#unmounting) and [Linux mount adapter](mount-linux.md#unmounting).

## Providers

`LinkedProviders` in `providers.rs` opens an account for a mount. It knows three providers. Any other name fails with -1004.

| Provider | Account                                                                                            | Storage                                        | Calls at once                                                                      |
| -------- | -------------------------------------------------------------------------------------------------- | ---------------------------------------------- | ---------------------------------------------------------------------------------- |
| `gdrive` | The Google account's email                                                                         | [Google Drive mount provider](mount-gdrive.md) | 16, the helper's `Options::max_calls`                                              |
| `sftp`   | The server as the app's `sftp://` URIs write it: `<user>@<host>`, with `:<port>` when it is not 22 | [SFTP mount provider](mount-sftp.md)           | 4, `marlin_sftp::MAX_CALLS`                                                        |
| `smb`    | The saved SMB server's host as the user saved it, such as `nas.local`                              | [SMB mount provider](mount-smb.md)             | 4 calls, `PROCESSES`. Uploads run on 4 processes of their own, `UPLOAD_PROCESSES`. |

**A provider's own call limit.** `Providers::open` returns an `Opened`: the provider, and the number of calls a mount of it runs at once when that is not the helper's own. The number replaces the helper's `Options::max_calls` for that mount, higher or lower. It can also name how many uploads run at once, which replaces `Options::max_uploads`. SMB does, because each upload runs on a process of its own ([decision 0010](decisions/0010-smb-uploads-run-on-their-own-processes.md)). Each mount has its own slots, so a slow server holds up only its own mounts.

**Opening a Google account** makes no request. The helper finds Marlin's OAuth client and builds the provider on the account's [saved sign-in](mount-gdrive.md#the-saved-sign-in). A build with no OAuth client, such as a dev build with no `src-tauri/.env`, fails here with -1005, "this build of Marlin has no Google OAuth client". No text from the OAuth client loader reaches a log or a response: it can hold a file path. The helper's `app-test` feature, for the real-app tests only, swaps in a fake Google and a test keychain: see [A test that mounts](testing.md#a-test-that-mounts).

**One saved sign-in per account, for the life of the helper.** It keeps the refresh token in memory, so an unmount and a new mount of the account read the keychain once in all.

**Opening an SFTP server** makes no request. The helper parses the account with `marlin_sftp::parse_authority`, the function the app's `sftp://` views use. An account that does not parse fails with -1005, "the account is not an SFTP server: user@host, or user@host:port".

- **One `SftpAccount` per account, for the life of the helper**, keyed by the user, the host in lower case, and the port: a saved server matches its host in any letter case. So a sign-in the server refused stays refused across an unmount and a new mount, and a refused password is never sent again. Each mount gets a new `SftpProvider` on that account, and its SSH connection closes when the mount goes.
- **The helper reads the same files as the app:** the saved servers in `sftp-servers.json` (`marlin_sftp::servers_path`), the host keys in `~/.ssh/known_hosts`, and the password or a key's passphrase from the keychain. A refused key or agent sign-in, and an attempt that failed before the sign-in, wait 60 seconds before the next try: see [SFTP mount provider](mount-sftp.md#the-account).
- **An agent sign-in uses the helper's own `SSH_AUTH_SOCK`.** The app starts the helper with the app's environment, so the helper reaches the agent the app would. A helper started without it answers -1013 for an agent server.
- **The name** comes from `mount_name::build("sftp", account, …)`: `sftp-deploy@build.example.com`, or `sftp-deploy@build.example.com_2222` with a port, because `:` becomes `_`. Nothing in the app stores an SFTP mount name yet (#377).

**Opening an SMB server** makes no request either. The helper builds the provider on the server's sign-in and on the `marlin-smb` beside it (see [Building and bundling](#building-and-bundling)). It never checks that the server is saved: the first call does. A missing or empty `marlin-smb` file fails the first call with -1005 and the text "SMB support not available. The marlin-smb helper is missing.", before any keychain read. A `marlin-smb` that cannot load Samba fails with -1005 and a text that says how to install it.

**One sign-in per SMB server, for the life of the helper.** The helper keys it by the host in lower case, because saved servers match a host in any letter case. A sign-in the server refused stays refused, so a new mount never sends that password again. After a refusal, each call reads the keychain again and sends the saved sign-in only when it differs from the refused one. So a password refused for a reason that passes, such as a locked account, stays refused until the helper restarts: see [The sign-in](mount-smb.md#the-sign-in).

**Two spellings of one host.** The mount table keys a mount by the account as the request spells it. So `NAS` and `nas` could be two mounts of one server, each with its own processes. The names `mount_name::build` makes for them differ only in letter case, so the second mount fails with -1002. The app sends the host as saved, and a saved host keeps its first spelling.

**The first call.** Before a `mount` makes any folder, the helper asks the provider for the account's free space, with the limits of any call of a mount. For Google that is one request to the Drive API, and a token request before it when the helper holds no fresh token. For SFTP it is the connection, the sign-in, and one `statvfs@openssh.com` request; the sign-in can read the keychain or ask the SSH agent. For SMB it is a share listing, then a free-space request for each share until one answers. On macOS, an SFTP or SMB server on the local network can bring up the Local Network prompt here, and the connection waits up to 20 seconds for the answer inside the call's limit ([macOS Local Network access](location-providers.md#macos-local-network-access)). A failure leaves no folder:

| The call ends with                   | Code  | Text                                                |
| ------------------------------------ | ----- | --------------------------------------------------- |
| `SignInNeeded`                       | -1013 | "the account needs a new sign-in"                   |
| `Offline` or `TimedOut`              | -1014 | "the account's storage could not be reached"        |
| `AccessDenied`                       | -1005 | "the account's storage does not let Marlin read it" |
| `Other`, or any other provider error | -1005 | The error's own text                                |

-1013 tells the app to offer a new sign-in without reading the text. For SFTP it also covers a server that is not saved, a host key that is not in `known_hosts` or does not match it, and a server whose saved user is not the account's. A caller recovers by opening the server through the app's `sftp://` code, which asks the user to trust an unknown key or opens the connect window, and then sends `mount` again. A newly trusted host key, another password, another key path, or another passphrase is tried at once. The same key or agent sign-in that the server refused answers -1013 with no connection for 60 seconds, so a caller sends `mount` once and does not repeat it at once. A password the server refused is not sent again while the helper runs: the user saves another password, or the helper restarts. -1014 means no answer came. For SFTP that includes a server that closed the connection during the sign-in. An `Other` stays -1005, and its text says what failed: for Google a 5xx or a rate limit, for SFTP a `known_hosts` the helper cannot read or a server that does not start SFTP, for SMB no `marlin-smb` or no Samba on this machine. A later try can work for -1014 and for a Google or SFTP `Other`.

- **Why the helper asks.** A mount starts as `mounted`, and its [health](#health) only changes at a provider call. A mount that came up while the remote was out of reach would show `mounted`. A token is no proof: the helper can hold one from an earlier mount.
- **A mount needs its remote at the start.** Send `mount` again when the network is back. A mount that is already up survives a lost network: it shows `offline` and recovers by itself.
- **The rule is the mount table's, not Google's.** It is in `Mounts::mount`, so every provider gets it. `Providers::open` need not reach the remote.

## Dead mounts

A dead mount is a mount whose server was killed. The OS still lists it, and nothing answers it. A helper that crashes or is killed with `kill -9` leaves one for each mount it served. A restart of the machine clears them all.

| OS      | A listing of a dead mount fails with                | What clears it                    |
| ------- | --------------------------------------------------- | --------------------------------- |
| Linux   | "Transport endpoint is not connected" (`ENOTCONN`)  | `fusermount3 -u -z <folder>`      |
| macOS   | "Device not configured" (`ENXIO`)                   | `diskutil unmount force <folder>` |
| Windows | Nothing: the mount point goes away with the helper. | Nothing. The adapter is #375.     |

`stat` proves nothing: on both systems it can still succeed on a dead mount. A plain unmount (`fusermount3 -u`, `umount`, `diskutil unmount`) fails while any process has its working folder inside, for example a terminal the user left there. So the helper uses the lazy form on Linux and the forced form on macOS. On macOS it unmounts through DiskArbitration, as for every unmount there: see [macOS mount adapter](mount-macos.md#unmounting). Nothing serves a dead mount, so no open file is lost.

The helper clears dead mounts at two moments:

- **The sweep, when the helper starts.** It looks at each mount point on the list: see [The mount folder](#the-mount-folder). A path that is gone is dropped from the list. A file or a symbolic link is left on disk and dropped from the list. A folder is checked for a dead mount: the helper unmounts one, then removes the folder if it is empty. A folder that holds anything, and a live mount, stay, and stay on the list. It never deletes anything but an empty folder, and it never touches a path that is not on the list. A missing list is empty. A list that cannot be read or parsed is left as it is: the sweep touches nothing (logging `helper.mount_points_unreadable`), and nothing counts as the helper's.
- **A `mount` request.** If a dead mount is at the mount point, listed or not, the helper unmounts it and then mounts. The provider is opened and asked first, so a provider error (-1004, -1005, -1013, -1014) comes before this.

**A dead mount the helper cannot clear** does not stop the helper. These three places report a listed dead mount the sweep could not clear:

- `deadMounts` lists it. The request looks at the listed mount points each time, so a mount leaves the answer once it is cleared. `name` is the mount name, with the prefix removed. `mountPoint` is the full path.
- A `mount` at that folder fails with -1012 and leaves a `failed` entry. The next `mount` tries to clear it again.
- The sweep logs `helper.dead_mount` with the mount point and what the unmount command reported.

A `mount` that finds a dead mount it cannot clear, listed or not, fails with -1012.

The user can then run the command from the table by hand. If that fails too, a restart of the machine clears every mount.

**Limits.**

- A listed folder is the helper's. The helper treats any listed folder whose listing fails with the error in the table as a dead mount, whoever mounted it. A folder that is not on the list is not one of the helper's dead mounts, even when a listing of it fails. Neither OS offers a surer sign that a server is gone.
- The checks have no time limit. A listed mount that another program serves, and that never answers a listing, holds up the start of the helper and a `deadMounts` request. Any such mount at a mount point, listed or not, holds up a `mount` there. A mount of Marlin's own cannot do this: the core puts a time limit on every call.

**Tested (risk 6 in [decision 0001](decisions/0001-mount-architecture.md)).** The sweep cleared a real dead mount with a process sitting inside it, on Linux (a Debian 12 container, `fuse3` 3.14, 2026-11-13) and on macOS 27.2 (macFUSE 5.5.0, FSKit backend, `diskutil unmount force`, 2026-11-30). No restart was needed on either. Windows waits for its adapter (#375).

## Health

The helper judges a mount's remote from how each provider call ends. After [the first call](#providers) of a mount, it makes no calls of its own. A mount that nothing reads keeps its last state.

| The call ended with                                                             | Kind          |
| ------------------------------------------------------------------------------- | ------------- |
| A value, or any error not listed below (not found, access denied, and the rest) | answered      |
| `SignInNeeded`                                                                  | auth-required |
| `Offline`                                                                       | offline       |
| `TimedOut`, or `Other`                                                          | degraded      |

An answered call sets the failure count back to 0 and the mount back to `mounted`. Any other call adds 1 to that count.

- `SignInNeeded` moves the mount to `auth-required` at once. The remote itself said the sign-in is gone, so there is nothing to wait for.
- After 3 failures in a row of any kind (`FAILURES_IN_A_ROW` in `mounts.rs`), each `Offline` moves the mount to `offline`, and each `TimedOut` or `Other` moves it to `degraded`. One slow call or one dropped connection does not change the state.
- A run of failures only makes the state worse, never better. The order is `degraded`, then `offline`, then `auth-required`. The first call the remote answers moves the mount back to `mounted`.

The helper sends one `mountChanged` per change of state, not one per call. Failed calls that leave the state as it is send nothing.

Each mount has its own count. One mount never changes another.

Only a mount that is up shows its health. `starting`, `unmounting`, and `failed` win. A failed unmount puts the mount back with its current health: calls that end during the unmount still count.

A health state carries no `error`. The helper logs the text of a failure the provider could not name: see [Logs and secrets](#logs-and-secrets).

A mount recovers by itself. In `auth-required`, the next call the remote answers after the user signs in again moves the mount back to `mounted`. No unmount is needed. An `unmount` and a `mount` also work. A `mount` of an unhealthy mount returns its status and mounts nothing.

The state changes only at a provider call. A read that a cache answers makes none. The core reuses a folder listing and a node's attributes for 5 seconds and the free space for 30 seconds, and the OS caches too. After a sign-in, the state can stay `auth-required` until something reads the mount past those caches.

`degraded` covers the core's time limit. That limit includes the wait for a free call slot. A mount whose slots are all held by slow calls becomes `degraded` too.

Results count in the order the calls finish. A call that finishes later is later evidence. A mount runs as many calls at once as its call limit allows (see [Providers](#providers)), so a call that started before a `SignInNeeded` and finishes after it can show `mounted` for a moment. The next call corrects it.

## Unsent files

A file's new bytes go into a spool folder on this computer. The upload runs after the last writer closes. [Decision 0005](decisions/0005-mount-writes.md), choices 5, 8, and 10, says what that means. This section is the helper's part.

The spool root is `marlin/spool` under the data folder, and `marlin-dev/spool` in a dev build: see [Running it](#running-it). On macOS the `marlin` folder also holds the app's own files, and each folder holds its build's socket. It is not a cache folder, which the OS and cleanup tools may empty. `--spool` replaces the root.

Each account has one folder: `<spool>/<provider>/<account folder>`, mode 0700.

The account folder name keeps `a-z`, `0-9`, `@`, `.`, `_`, `+`, and `-`. Every other byte is written `%XX` in uppercase hex, and so is a `.` at the start. Upper case letters are escaped too. Two accounts that differ only by letter case then get two folders on a disk that ignores letter case. The mount name is not the folder name. A later account can be given the name of one that was removed.

Before a mount takes the folder, the helper checks it:

- It makes the folder when the folder is missing.
- The path must be a real folder. A file or a symbolic link leaves the mount read-only.
- When the mode is not exactly 0700, the helper sets it to 0700. A folder the user does not own fails that step, and the mount comes up read-only.

The helper locks `<spool>/<provider>/<account folder>.lock` and holds it until the mount's uploads have stopped. The helper's own lock is per socket. Two helpers on two sockets could both recover one spool and upload it. The second mount comes up read-only. It takes writes only when it is mounted again after the first has let the lock go.

A mount is read-only in two cases. The status then carries `readOnly`.

| `readOnly`                            | When                                                                                                |
| ------------------------------------- | --------------------------------------------------------------------------------------------------- |
| `{"reason": "provider"}`              | The provider has no write calls. No spool folder is made.                                           |
| `{"reason": "spool", "message": "…"}` | The spool folder could not be made or read, or another helper holds its lock. `message` says which. |

A read-only mount uploads nothing and deletes no unsent bytes. The user can still read. A recovery that failed partway may already have tidied stale records.

`unsent` answers `{provider, account, mountId, files, unplaced}` for a mount that takes writes. It answers `null` for an account with no mount, and for a mount that takes no writes now: one that is starting or failed, a read-only one, and one whose unmount has stopped its uploads. `readOnly` in the status says whether a mount that is up is read-only. `retryUnsent` and `discardUnsent` answer -1015 in the same cases.

`mountId` is a UUID made when the mount attempt starts. `retryUnsent` and `discardUnsent` send it back. A list kept across a remount or a helper restart must never name another mount's files, because a discard drops bytes for good. A `mountId` from an earlier attempt, a string that is not that UUID, or a node with no unsent bytes is -1015.

Each file is `{node, name, path?, size, state}`. `name` is the file's name as the remote gets it, with no folder. `node` is the core's node number. It only means something together with `mountId`. `path` is the file's mount-relative path, as `locate` answers one, so two files of one name in two folders show apart.

**`path` is missing when the core holds no node for a folder on the way.** The core builds it from the nodes it holds, with no call to the remote, because it builds the list every 500 ms. It lets a folder's node go once the OS forgets it, and a file recovered from an earlier run can sit in a folder that nothing has opened since. So a file saved in this run of the mount has its path while its folders stay known to the OS, and a recovered file gets one once a program opens its folder.

| `state`     | Meaning                                                                                                                                                                                                                                                                                                                              |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `open`      | A writer has the file open. A closed new file that is still empty also shows `open` while another file of the mount is open for writing, because it waits for those writers too, unless an upload of it runs or its last try failed or was refused ([decision 0012](decisions/0012-empty-new-files-wait-for-the-mounts-writers.md)). |
| `waiting`   | No writer has it open, and no upload of it runs. It waits for the settle time, or for a free upload slot.                                                                                                                                                                                                                            |
| `uploading` | An upload of its current bytes runs. `sent` is how far the provider has reported.                                                                                                                                                                                                                                                    |
| `failed`    | The last try failed for a reason that can pass. `error` is the text. The next try comes by itself.                                                                                                                                                                                                                                   |
| `refused`   | The remote refused the last try: the account may not change the file, or the remote cannot take it. `error` is the text. No try comes by itself: `retryUnsent`, a new edit, a new modified time, or a rename starts one. The next mount of the account tries it once ([decision 0008](decisions/0008-read-only-files.md)).           |

While a retry runs, the file shows `uploading` and its last error is gone. A failed retry shows the new error. The app does not need the old one.

A file whose record says an earlier run may have sent it checks the remote first. It shows `uploading` with `sent` 0 meanwhile.

The helper looks at each mount's unsent files every 500 ms (`UNSENT_EVERY` in `mounts.rs`) and sends `unsentChanged` when they changed. An unmount also sends one last `unsentChanged` before `unmounted`, which can repeat the one before it. The body is the same shape as an `unsent` answer. A client that falls behind calls `unsent`.

`retryUnsent` sends a failed or refused file now. `discardUnsent` drops the unsent bytes. An item shows the remote's bytes again. A new file is never uploaded. A discard that waits too long for the mount's other changes is -1016. Both calls work while the mount is up, and while an unmount waits for uploads.

`unplaced` lists spool files from an earlier run that have no readable record. They are kept and never uploaded. The user can open them at those paths.

## Adding an adapter or a provider

`mounts.rs` has the three traits:

- `Adapter::mount(vfs, mount_point)` serves a `marlin_vfs::Vfs` at an empty folder and returns a `Session` once the OS shows the mount.
- `Adapter::is_dead_mount(mount_point)` says whether a [dead mount](#dead-mounts) is there. A symbolic link is never one. `Adapter::unmount_dead(mount_point)` unmounts it and leaves the folder.
- `Session::unmount()` unmounts. After an error the mount must still be served. On a session that has already ended, it succeeds without doing anything.
- `Session::ended()` returns a future that resolves once the OS has ended the session, after any unmount, the helper's or one from outside. It never resolves while the mount is still served. `Session::has_ended()` says the same without waiting. This is how an adapter tells the helper that its mount is gone: see the rules in [Mounts](#mounts). In `marlin-fuse` they are `Mount::ended` and `Mount::has_ended`.
- `Providers::open(provider, account)` returns an `Opened`: the `marlin_vfs::Provider` for an account, and its own call limit when it needs one. `account` names the account and is never a secret. The provider reads its own credentials from the OS keychain. It need not reach the remote: the mount table makes [the first call](#providers).

A provider's errors decide a mount's [health](#health). `VfsError` in `marlin-vfs/src/error.rs` says which error to return: `Other` is for a failure of the remote, never for one item, and its text holds no file name and no secret, because the helper logs it. After `SignInNeeded`, a provider reads the keychain again on its next call, so the mount recovers without an unmount.

`main.rs` passes one adapter and one `Providers` value to `Server::bind`. The adapter is `OsAdapter` in `adapter.rs`. It mounts through `marlin-fuse`, which has a Linux half and a macOS half. The `Providers` value is `LinkedProviders`, which opens `gdrive`, `sftp`, and `smb` and refuses every other name. Another provider is one more arm in its `open` and one more method. An adapter lives in its own crate, so `marlin-mount` implements `Adapter` for it in a few lines and the adapter crate does not depend on the helper. Both values are in the library, not in `main.rs`, so a test can run the real server with them inside the test process.

## Logs and secrets

The helper writes one JSON object per line to stderr: `timeMs`, `level`, `event`, and the fields of the event. It logs its start and stop, a failed start, a dead mount the sweep could not clear, a mount-point list it cannot read (`helper.mount_points_unreadable`), a failure to set the mount folder's mode or access list (`helper.mount_folder_acl`), a failed unmount at a signal, a refused connection, a line that was too long, and each mount state change with the mount's status (provider, account, name, mount point, state, error, readOnly). It logs `mount.spool_failed` when a mount comes up read-only because the spool folder failed, with the provider, the account, and the message. It logs `mount.left_unsent` when an unmount leaves files in the spool, with the provider, the account, how many files still have to upload, and how many are unplaced. It logs nothing else from a request, and never file names inside a mount or file contents.

**A provider failure with a text.** When a provider call ends with `VfsError::Other(text)`, the helper logs `mount.call_failed` with the provider, the account, and the text, passed through `redact`. A mount gets a call for every file the OS touches, so a mount logs the same text once a minute at most. Another text is logged at once. A first call that fails with a text logs both this line and the `failed` state. `Offline`, `TimedOut`, and `SignInNeeded` carry no text. The state change they cause is the log line.

**What a provider logs through the `log` crate goes nowhere.** The helper links no backend for it. So the lines `marlin-smb-client` logs, which name the `marlin-smb` path and can hold the user's name, are dropped. So is what `marlin-smb` writes to its stderr, which the provider reads and logs through the same crate.

Whoever starts the helper must point stderr at a file or `/dev/null`, never at a pipe. The helper drops a log line it cannot write, but a pipe that is full and never read blocks it.

The app points it at `marlin-mount.log` in the app's log folder: `~/Library/Logs/com.marlin.filebrowser/` on macOS, and `~/.local/share/com.marlin.filebrowser/logs/` on Linux. The file has mode 0600. Lines are added to it across helper starts. When the app starts a helper and the file is over 1 MiB, it first renames the file to `marlin-mount.log.old`, which replaces the one before.

No secret crosses the socket or the command line. The text inside a `MountError` must hold no credential. As a backstop, `MountError` prints through `redact`, which masks bearer tokens, the values of fields such as `access_token` and `password`, and the user and password in a URL. That is the only way the text reaches a log line, a status, or a response. `redact` masks the word that follows `token:`, `password=`, `Bearer`, `Basic`, and the like, so word an error so that its cause does not sit there.

## Testing

`cd src-tauri && cargo test -p marlin-mount` needs no kernel driver, no network, and no account. It compiles the helper against the half of `marlin-fuse` for the machine it runs on. From a Mac, `src-tauri/crates/marlin-fuse/test-in-docker.sh` covers the Linux half.

- `tests/control.rs` runs the server on a real socket in a temporary folder, with a fake adapter and the core's `MemoryProvider`. The fake adapter can hold a mount or an unmount open, so the tests for two requests at once do not depend on timing. A fake session ends when its unmount succeeds, as a real one does, or when a test ends it, as an unmount from outside would: the mount then leaves the table and its folder, and the account mounts again; the end of an earlier session leaves a new mount of the account alone; and a `mount` that comes before the take-down takes the ended mount down and mounts again. One test mounts for real through `OsAdapter`, unmounts from outside with `fusermount3 -u` or `umount`, and checks that the mount leaves the table and its folder and that the account mounts again; it runs only in `test-in-docker.sh` and `test-on-mac.sh`. The fake adapter keeps each mount's `Vfs`, so a test writes a file through it and sets failures with `MemoryProvider::fail_with`. The harness gives each mount a spool in the temp folder and a settle time of 50 ms. The spool tests cover a private folder, a failed upload, a refused upload, retry, discard, a wrong `mountId`, an unmount that leaves a failed file, an unmount that waits for an upload, an unmount that does not wait for an empty file an open writer holds back, a discard that ends that wait, a shutdown that waits, a mount sent during that wait (-1009 at once), a signal that ends an unmount's wait, a spool path that is a file, a folder with mode 0755 or 0500, a symbolic link, two helpers on one spool, an unmount that waits for a discard held up by a folder being made, and a spool file with no record. No test here covers a provider that cannot write. One test checks that a provider's own call limit replaces the helper's, below and above it. The tests of `locate`, `identify`, and `refresh` cover a name with a ` (2)` suffix, a new file, a missing item, an item the mount shows in no folder, a listing older than the item, a refresh that shows another client's file, a read-only mount, and a mount that is not up. The tests of `thumbnail` cover a picture written to the named file with mode 0600 and no read of the file, a file with no picture, a folder, a file with unsent bytes, a new file, a file that already exists, a relative path, a missing item, and a mount that is not up. The tests of `copy` cover a file and a folder copied with no upload and no read and listed at once, a file with unsent bytes, a new file, a folder holding a file with unsent bytes, a read-only folder, a folder that takes no new item, a read-only mount, a taken name (also for a source that may not use the copy), a copy that fails partway and removes what it made, one that cannot remove it and answers -1021, a missing source and destination, a `to` with no name and an empty `from`, and a mount that is not up. The rules only the core's own tests can set, such as a `.DS_Store` left out of a folder copy, are in `tests/conformance.rs` of `marlin-vfs`.
- One test starts the built binary and checks its flags, a refused mount, and a clean exit. A start with `--root` and no `--mount-points`, one with only a `--socket` in a temporary folder, and one with a `--prefix` that holds a `/` each exit with status 2 within 5 seconds and leave their temporary home folder empty. **A test never sends provider `gdrive` or `smb` to the plain built binary.** On a developer's machine that would read the real keychain, and for `smb` the real saved servers. Those tests use the provider name `memory`, which the binary does not know. The one exception is the SFTP agent test in `tests/sftp.rs`: it sends `sftp` for an agent server, which reads no keychain, to a built helper started with a temporary `HOME`. The real-app test `app-tests/gdrive-mount.test.ts` sends `gdrive` to the helper's test build, which reads the test keychain and talks to a fake Google.
- One test reads the log. The server runs inside the test process, so the test points the process's stderr at a file while it makes the failed calls. It moves tokio's clock a minute ahead to see the same text logged again.
- `tests/gdrive.rs` runs the real server with `OsAdapter` and `LinkedProviders` against a fake Google: one `wiremock` server from the test-only crate `marlin-test-google` that is the Drive API and the token endpoint, and the in-memory keychain. For a refresh, the token endpoint takes only the refresh token the fake Google knows, `refresh-1` unless a test changes it. For a first sign-in, it takes only the code its sign-in page gave. It talks to the server through `Client`. Four tests run on any Unix: a sign-in that is gone (-1013), Google out of reach (-1014), a Drive API that answers 503 or 403 (-1005), and a missing OAuth client (-1005). Each fails and leaves no folder. Two tests mount through FUSE and run only in `test-in-docker.sh` and `test-on-mac.sh`. The first lists a folder that Google sends in two pages, with a duplicate name, a `/` in a name, and a Google Doc, reads a file whole and at an offset, reads the Doc's link file and checks its size, lists `Shared with me` and reads a file inside its shared folder, checks that a write, a delete, and a rename fail with `EROFS` because the spool path is a file, and checks that the fake Google got nothing but GETs and one token request, and mounts the account a second time, which asks Google again though the helper still holds a token. The second rejects the sign-in, waits for `auth-required`, signs in again, and waits for `mounted`. Its first status takes writes.
- `tests/sftp.rs` runs the real server with `OsAdapter` and `LinkedProviders` against OpenSSH's `sshd`, run as the user on 127.0.0.1 behind a TCP relay (`marlin-test-sshd`), with the in-memory keychain. Four tests run on any Unix with `sshd`. Three cover an unknown or changed host key (-1013, and the trusted key tried at once), a server out of reach (-1014), a server that is not saved or refuses the key (-1013), an account that does not parse (-1005), and a refusal kept across two spellings of one host. They run with an adapter that refuses to mount, so a regression cannot mount a server: a mount that reaches it got past its first call. The fourth starts the built helper with a private `ssh-agent` in `SSH_AUTH_SOCK`, then without it. It proves the sign-in worked by putting a file in the mount point, so the mount fails with -1017 after its first call. Four tests mount through FUSE and run only in `test-in-docker.sh` and `test-on-mac.sh`: a server mounts at `sftp-<user>@127.0.0.1_<port>`, `cat` reads a file whole, a read at an offset works, and a create, a write, a new folder, a rename, and a remove reach the server, a process inside a renamed folder keeps working, and the SSH connection closes with the unmount; a call on a frozen server fails at the mount's call limit while another mount reads (macOS hands the reader `ETIMEDOUT`; Linux reads the page again, and that call runs on a new connection); a cut connection is rebuilt on the next call, and a server that closes every new connection makes the mount `offline` and then `mounted` again. The fourth runs on a Mac only: Finder lists a folder of the mount and copies a file out of it. It drives Finder, so ask before running it on a Mac someone is working at.
- `tests/smb.rs` runs the real server with `OsAdapter` and `LinkedProviders` for SMB. Two tests run on any Unix: a missing or empty `marlin-smb` fails with -1005 and leaves no folder, and a fake `marlin-smb` that refuses every sign-in shows that a refusal is kept for the server in any letter case, and that a new password is sent once. Two tests mount a Samba server through FUSE and run only in `test-in-docker.sh` and `test-on-mac.sh`. They need the `marlin-smb` beside the built helper: the scripts run `cargo build -p marlin-smb` first. The first refuses a wrong password (-1013) and then mounts with the right one, lists the shares and a folder, reads a file with `cat`, reads a 20 MiB file whole and at an offset past 16 MiB, gets `EACCES` for a share the user may not open, writes a new file, makes a folder, renames a file into it, and removes the new file, each of which shows on the server. It overwrites an existing file only when libsmbclient is 4.23 or later. It then kills the mount's `marlin-smb` processes, lists the folder again, finishes one more upload, and checks that an unmount ends every `marlin-smb` process, the upload processes included. The second mounts two servers, stops one with `SIGSTOP`, and checks that the other lists its folder while a call to the stopped one waits, that the waiting call fails with `ETIMEDOUT` after the mount's 10-second limit, that the mount turns `degraded`, and that it turns `mounted` again once the server runs.
- The fake adapter can call a folder a dead mount, and can refuse to clear it. Tests cover the sweep, `deadMounts`, and error -1012 that way, and a `mount` that clears an unlisted dead mount and then mounts. A unit test in `marlin-fuse` (`src/lib.rs`) checks the real rule on a folder, a missing path, and a symbolic link.
- A test gives the helper a root that holds a folder the helper did not list, with a file in a mount point and a dead mount beside it: the sweep, `deadMounts`, and a failed `mount` (-1017) leave it as it was. A file or a link at a listed mount point fails with -1017 and stays, and so does the link's target. A listed folder that holds a file fails with -1003, the message names it, and the file stays. A list file that holds text that is not JSON, or bytes that are not text, is left as it is: a `mount` at a folder that holds a file fails with -1008, names the list file, and changes neither. A list that names a folder without the prefix, or one with it outside the mount folder, is left as it is the same way: every folder stays, and a `mount` fails with -1008. The sweep drops a listed link from the list and leaves the link on disk. The first mount test checks that a new mount point is listed. Another checks that an empty folder at a mount point is listed and mounted. One more deletes the list while a mount is up and checks that the unmount leaves the mount's folder. A missing list reads as empty, and any other read error or bad JSON panics the test that reads it. A prefix test checks that an unmount removes the prefixed folder and clears the list, and that a 249-byte name with the `Marlin-` prefix fails with -1001.
- A unit test in `marlin-mount-client` checks that a build with debug assertions picks the dev build's socket, spool, and mount-points file. On macOS it also checks the `~/Library/CloudStorage` root and the `MarlinDev-` prefix. Elsewhere it checks the `Marlin Dev` root and an empty prefix. It runs only in such a build, so no test covers a release build's paths. Another test there checks that a long mount name stays within 245 bytes.
- A macOS unit test in `main.rs` checks that `make_cloud_storage` makes a missing folder with mode 0755 and one access-list entry, `group:everyone deny delete`. After that folder is set to mode 0700, another call leaves the mode and leaves the access-list lines as they were. The test clears the access list when it ends.
- `src-tauri/crates/marlin-mount/test-sweep.sh` makes a real dead mount and a live one with the spike programs in `spikes/mount-hello/`, writes them on a list with an empty folder and a folder that holds a file, and makes an unlisted empty folder. It starts the built helper with `--prefix` and `--mount-points` and checks that the dead mount and the empty listed folder are gone, that the unlisted folder stays, and that the list is exactly the live mount and the folder that holds a file. Run it on a Mac with macFUSE, both of its switches on: `test-on-mac.sh` runs it there. `test-in-docker.sh` runs it on Linux.
- `tests/client.rs` tests `Client` against the built helper: the first connect starts it, a second one reuses it, it outlives its client, it runs in its own process group, `shutdown` stops it, and `ask_to_stop` returns at once and the helper still exits. A fake helper, a plain socket listener in the test, covers another protocol version, a refused shutdown, and a notification in front of an answer.
- The Tauri layer in `src-tauri/src/mount_helper.rs` has one test of the request at quit, outside the async runtime and with no helper, and tests of the mount table: which mount holds a path, and which answer loses to a newer notification. One test sends files in a Google Drive mount through the thumbnail service's `prepare` and `generate`, against a fake helper: Drive's picture in a folder only the user may read, no picture, unsent bytes, a picture that does not decode, a file in an SFTP mount and a path in no mount (neither asks the helper), and a thumbnail cancelled before the helper writes. The real-app test `app-tests/gdrive-mount.test.ts` adds a Google account and waits until the app has mounted it, which sends `mount` to a test build of the helper, and lists the mount: see [A test that mounts](testing.md#a-test-that-mounts). It then follows a file written into the mount through the window's unsent list, which runs `list_mounts`, `list_unsent_files`, `mount-changed`, and `unsent-changed`. The test polls `get_mount_status` while the window's own `mount_account` runs. After its own `unmount_account`, it asks for an automatic `mount_account` until the answer is `unmounted`, then checks that a user's one mounts. It clicks the row's Eject and sees the mount go, then clicks the account and sees it mount again. It clicks Disconnect and sees the mount and the account go, then adds the account again and sees it mount by itself. Those are the six commands the real-app test runs. `e2e/unsent-files.spec.ts` tests the window's store and list against mocked commands and events. `e2e/saved-account-mounts.spec.ts` checks that a saved Google account is mounted at launch and that Disconnect unmounts it before removing it, and each row's mark, Eject, Sign in, and the mount on a click. `src/__tests__/unit/components/MountState.test.ts` tests `rowView` for each state and error. `src/__tests__/unit/store/useMountStore.test.ts` tests the window's automatic mounts, a user's mount that waits for a request that is out, `mountPhase`, `mountFailure`, and `afterSignIn` against mocked commands. `mount_helper.rs` tests a mount the app saw go away. The `Exit` event, `mount-helper-closed`, and the other six commands have no test in the real app.
- `src-tauri/src/mount_address.rs` tests the address commands against a fake helper, with a temporary folder as the mount point: name and ID addresses, a ` (2)` name, an escaped name, the top folders, a mount that moved, an archive read from the mount, a Drive link over two accounts, and each failure the helper answers. `gdrive-mount.test.ts` sends the same commands to a test build of the helper against the fake Google.
- A signal is tested through the future that `Server::run` takes, not with a real `SIGTERM`. One test ends the server's runtime after a signal, as `main` does, and checks that a mount the signal could not unmount is dropped.
- The check of the connecting user's ID has no test. It needs a second user account.
