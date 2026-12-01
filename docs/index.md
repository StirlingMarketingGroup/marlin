# Marlin wiki

Start here. Each line says what a page answers. The rules for keeping these pages true are in [`AGENTS.md`](../AGENTS.md), under "Keeping the wiki true".

## How the app works

| Page                                           | Read it to learn                                                                                                                                                                                                                                                  |
| ---------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [Architecture](architecture.md)                | What runs where: the three processes, the Rust modules, the React windows and stores, and how they talk.                                                                                                                                                          |
| [Location providers](location-providers.md)    | How local folders, archives, Google Drive, SMB, and SFTP work today, and where that model breaks.                                                                                                                                                                 |
| [Thumbnails](thumbnails.md)                    | How a thumbnail gets requested, generated, and cached, for local and remote files.                                                                                                                                                                                |
| [Mount core](mount-core.md)                    | What the `marlin-vfs` crate gives a mount adapter and asks of a provider: nodes, names, limits, the write spool, and uploads.                                                                                                                                     |
| [Google Drive mount provider](mount-gdrive.md) | What the `marlin-gdrive` crate shows of a Google account in a mount, and how it changes one: folders, uploads, copies, link files, item IDs, errors, retries, Google's limits. Also the saved Google sign-in, and where the OAuth client ID and secret come from. |
| [SFTP mount provider](mount-sftp.md)           | What the `marlin-sftp` crate shows of an SFTP server in a mount: the top folder, links, reads, writes, free space, the account and its failed sign-in attempts, the connection, and errors.                                                                       |
| [SMB mount provider](mount-smb.md)             | What the SMB provider in `marlin-smb-client` shows of a saved server, and how it changes one: shares, links, item IDs, reads, writes, its `marlin-smb` processes, the saved sign-in, and the errors.                                                              |
| [Mount helper](mount-helper.md)                | How the `marlin-mount` process is built, bundled, and controlled: its socket, its protocol, the rules of its mounts, the providers it links, and the app's commands and events for it.                                                                            |
| [macOS mount adapter](mount-macos.md)          | How `marlin-fuse` serves a mount through macFUSE: what the machine needs, the life of a session, and the tests.                                                                                                                                                   |
| [Linux mount adapter](mount-linux.md)          | How `marlin-fuse` serves a mount through FUSE: what the machine needs, how writes are served, the error table, and the tests.                                                                                                                                     |

## How to work on it

| Page                                  | Read it to learn                                                                                                       |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| [Testing](testing.md)                 | The test suites, what each one covers, and which ones CI runs.                                                         |
| [Release signing](release-signing.md) | How a release gets built, signed, and notarized, which secrets it needs, and where the Linux packages put `libzpl.so`. |
| [Licenses](licenses.md)               | Which licenses a dependency may have, how the check works, and which license texts each installer carries.             |

## Decisions

[`decisions/`](decisions/README.md) holds numbered decision records. A record says what we chose, why, and what we rejected, so later work does not reopen it.

| Record                                                                                                                             | Read it to learn                                                                                                                                                                                                           |
| ---------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [0001: Mount architecture](decisions/0001-mount-architecture.md)                                                                   | How remotes become native mounts (epic #368): the portable core, the adapter per OS, the helper process, and the risks.                                                                                                    |
| [0002: Node IDs follow lookup counts](decisions/0002-node-ids-follow-lookup-counts.md)                                             | How long a mount's node ID lasts, and why it is not the life of the mount.                                                                                                                                                 |
| [0003: Google Drive link files](decisions/0003-gdrive-link-files.md)                                                               | How a Google Drive mount shows Google Docs, Sheets, Slides, and shortcuts, which have no bytes to read.                                                                                                                    |
| [0004: Real-app tests](decisions/0004-real-app-tests.md)                                                                           | How a test drives the real app on macOS and Linux, and which other routes lost.                                                                                                                                            |
| [0005: Mount writes](decisions/0005-mount-writes.md)                                                                               | How a mount takes writes: what goes to the remote at once, what waits in the local spool, and what `close`, `fsync`, a conflict, and a crash mean.                                                                         |
| [0006: SMB mounts](decisions/0006-smb-mounts.md)                                                                                   | What an SMB mount is and what it is named, who starts `marlin-smb` for it, how many processes it runs, and where it gets the password.                                                                                     |
| [0007: Permanent delete](decisions/0007-permanent-delete.md)                                                                       | How a permanent delete runs on four threads without following a link or emptying another drive inside it, and why no native tool is used.                                                                                  |
| [0008: Read-only files](decisions/0008-read-only-files.md)                                                                         | How a mount shows a file the account may not change, what the core refuses, and why an upload the remote refuses stops and waits for the user.                                                                             |
| [0009: Window on mount paths](decisions/0009-window-on-mount-paths.md)                                                             | How Marlin's own window moves onto mounts (#377): mount paths in the window, provider addresses for input and storage, mounts at launch, what a computer that cannot mount gets, and the order the old provider code goes. |
| [0010: SMB uploads run on their own processes](decisions/0010-smb-uploads-run-on-their-own-processes.md)                           | Why an SMB mount runs byte calls on processes of their own, up to four, on top of the four call processes from 0006.                                                                                                       |
| [0011: Read-only folders](decisions/0011-read-only-folders.md)                                                                     | How a mount shows a folder the account may not add to, what the core refuses there, and why Finder's own files are still taken.                                                                                            |
| [0012: Empty new files wait for the mount's writers](decisions/0012-empty-new-files-wait-for-the-mounts-writers.md)                | When a new file that holds no bytes uploads, and why the placeholder files Finder removes during a copy stay on this computer.                                                                                             |
| [0013: Google Drive Shared with me](decisions/0013-gdrive-shared-with-me.md)                                                       | Which shared items a Google Drive mount lists in `Shared with me`, and how it keeps each one in one place.                                                                                                                 |
| [0014: The core asks once whether a folder takes new files](decisions/0014-the-core-asks-once-whether-a-folder-takes-new-files.md) | Why the first new file in a folder asks the remote whether the account may add there, how long the answer lasts, and why SFTP asks with an empty file it removes.                                                          |
| [0015: SMB asks the server's maximal access](decisions/0015-smb-asks-the-servers-maximal-access.md)                                | How an SMB mount learns whether a folder takes new files, why only `smbcacls` gives the server's answer, and what a folder it cannot read, or an older Samba, gets.                                                        |
| [0016: A second link file of one name keeps its ending](decisions/0016-a-second-link-file-of-one-name-keeps-its-ending.md)         | Why the second Google Doc of one name shows as `Notes (2).document.html`, so a move under that name keeps it a Doc, from Marlin and from Finder, and so does a copy through Marlin's paste.                                |
| [0017: An item keeps its shown name while the name is held](decisions/0017-an-item-keeps-its-shown-name-while-the-name-is-held.md) | Why a duplicate's ` (2)` stays with its item while the core's listing or the OS holds that name, so a batch move or delete reaches the items it named, and why a mark can outlive its duplicate.                           |
| [0018: A mount shows a link as a link](decisions/0018-a-mount-shows-a-link-as-a-link.md)                                           | Why a mount shows a remote link as a symbolic link, how the core keeps its target inside the mount, and what each call does with a link.                                                                                   |
| [0019: An SMB mount shows a Samba link as a folder](decisions/0019-an-smb-mount-shows-a-samba-link-as-a-folder.md)                 | Why an SMB mount cannot show a Samba link as a link, what a recursive delete through one does, and what a server's admin can set.                                                                                          |
| [0020: macOS mounts go in ~/Library/CloudStorage](decisions/0020-macos-mounts-go-in-cloudstorage.md)                               | Why a macOS mount lives in `~/Library/CloudStorage`, and why the helper lists the mount points it made.                                                                                                                    |

## Frozen history

[`plans/`](plans/) holds design documents written before the work was done. They show intent at the time. **They do not describe the current code**, and nobody updates them.

| File                                                     | What it was                                              |
| -------------------------------------------------------- | -------------------------------------------------------- |
| `plans/2025-09-09-roadmap.md`                            | The original product roadmap. GitHub issues replaced it. |
| `plans/2025-12-09-google-drive-integration-design.md`    | Design for the Google Drive provider.                    |
| `plans/2026-01-12-large-directory-performance-design.md` | Design for fast listing of very large folders.           |
| `plans/2026-01-14-smb-support-design.md`                 | Design for the SMB provider.                             |

## Not here

- Setup, install, and the feature list are in [`README.md`](../README.md).
- Theme file format is in `README.md` and [`src/themes/README.md`](../src/themes/README.md).
- Planned work is in [GitHub issues](https://github.com/StirlingMarketingGroup/marlin/issues).
