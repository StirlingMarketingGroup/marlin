# 0020: macOS mounts go in ~/Library/CloudStorage, and the helper lists the mount points it made

**Status:** accepted
**Date:** 2026-11-30
**Issue:** #746 (epic #368)

## Decision

On macOS, each mount is a folder directly in `~/Library/CloudStorage`, where Dropbox, Google Drive, and OneDrive keep theirs. The helper keeps a list of the mount points it made, and it sweeps, reports, and removes only folders on that list, on every OS. This replaces choice 5 of [decision 0001](0001-mount-architecture.md) on macOS, and the mount folder's marker file that #541 added.

1. **A mount's folder on macOS is `~/Library/CloudStorage/Marlin-<name>`.** `<name>` is the mount name the app builds and stores with the account (`mount_name::build`), so a Google account's mount is `Marlin-gdrive-ana@example.com`, beside Google Drive's own `GoogleDrive-ana@example.com`. A dev build's mounts are `MarlinDev-<name>`, so a dev build and a release build never share a mount point (#541).
2. **Linux and Windows keep `~/Marlin/<name>`.** A Linux disk tells letter case apart, so `~/Marlin` and a `~/marlin` checkout are two folders. Dropbox and OneDrive keep their folders in the home folder on Windows too. A dev build keeps `~/Marlin Dev`.
3. **The helper lists the mount points it made.** The list is a file in the helper's data folder, beside its spool: `mount-points.json`, an array of absolute paths. The helper adds a mount point to the list before it makes the folder, and drops it once the folder is gone, or a file or a link is in its place. The sweep at start, `deadMounts`, and every removal touch only listed folders. A folder the helper did not list is never changed, swept, or removed. Every listed path is a folder directly in the mount folder whose name starts with the prefix. A missing list is empty. A list that cannot be read or parsed, or that names any other path, is left as it is: then nothing counts as the helper's, and a mount fails with an error that names the file. A helper started with its own `--root` must also be given its own `--mount-points`, and one started on its own `--socket` must be given both, so it never sweeps another helper's mount points.
4. **What is already at a mount point.** An empty folder is the helper's: one it did not make goes on the list, since it holds nothing to lose. A folder not on the list that holds anything, and a file or a link whether listed or not, fail the mount with -1017 (`MOUNT_POINT_TAKEN`) and stay as they were. A listed folder that holds something fails with -1003 (`MOUNT_POINT_NOT_EMPTY`). A dead mount at the mount point is cleared first, whoever made it: it serves nothing, so clearing it loses nothing.
5. **A missing mount folder is made.** On macOS, a missing `~/Library/CloudStorage` gets the mode and the access list macOS gives it: `0755`, and `group:everyone deny delete`. The helper makes it only once it has taken its socket, so a second helper makes nothing. A `mount` that finds it missing later makes it without the access list.
6. **A stored mount name has at most 245 bytes.** A folder name has at most 255 bytes on every OS, and the longest prefix, `MarlinDev-`, takes 10 of them.

## Why

**`~/Marlin` and a `~/marlin` checkout are one folder on a Mac,** because the disk ignores letter case. #541 kept the checkout safe with a marker file and -1017, but then a release build on a developer's Mac could mount nothing until the checkout moved.

**A Mac user expects a cloud folder in `~/Library/CloudStorage`.** Brian chose it on 2026-11-24 over `~/.marlin`: "following drop box sounds like a good idea here". A new folder in the home folder is clutter.

**The helper cannot own `~/Library/CloudStorage`.** macOS and other apps keep folders there, so the helper can neither mark it as its own nor sweep everything in it. It needs to know each folder it made, one by one.

**No release mounts anything yet** (#687 is the first change that makes one). So no user has mounts in `~/Marlin` to move, and the list needs no migration from the marker.

## Rejected

- **`~/.marlin`.** Hidden from Finder and from other apps' file dialogs, and reaching other apps is the point of the epic.
- **Owning every `Marlin-` folder by its name.** A name alone cannot tell a folder the helper made from one the user or another app made.
- **A marker inside each mount point.** The helper refuses to mount over a folder that holds anything, a live mount shows the remote's files instead of the folder's own, and a dead mount fails every read.
- **An extended attribute on each mount point.** A live mount answers for the mounted volume, and a dead mount fails every read, so the sweep could not read the mark when it needs it most.
- **The list on macOS and the marker elsewhere.** Two ways to own a mount point, for no gain: the list works on every OS.

## What follows

- On a developer's Mac, a dev build's old `~/Marlin Dev` folder, with its marker, stays where it is. It is not on the list, so the helper leaves it alone.
- A lost list (the helper's data folder removed) leaves empty mount folders behind, and never removes a folder the helper did not make. The next mount of a name takes its empty folder again.
- The app reads every mount point from the helper's mount table, so it needs no change.
- Not checked yet, on a real Mac: how a mount in `~/Library/CloudStorage` shows in Finder's sidebar and in Spotlight, whether macOS asks for any privacy permission, and whether macOS ever moves or removes a folder there that no File Provider app owns. [macOS mount adapter](../mount-macos.md) says what was found.
