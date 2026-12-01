# 0018: A mount shows a link as a link

**Status:** accepted
**Date:** 2026-11-30
**Issue:** #757 (epic #368)

## Decision

A mount shows a symbolic link on the remote as a symbolic link, as a local disk and sshfs do. A recursive delete then removes the link and never what it points to. A mount that shows a link to a folder as a folder lets `rm -r` walk into the link and remove the files of the folder it points to.

1. **The core knows links.** `Kind::Link` is an item with no bytes of its own that points at a place in the mount. Each adapter shows it to the OS as a symbolic link and answers `readlink`.
2. **The provider says where a link points, as names from the top of the mount.** `Provider::read_link` returns the remote names from the top of the mount down to the place the link names. That place need not exist. The provider reads the target the remote holds and resolves an absolute target, `.`, and `..` to names from the top of the mount. A `..` at the top stays at the top. The SFTP provider resolves them by the text of the path, so a `..` after a link inside a target can name another place than the server's own walk ([SFTP mount provider](../mount-sftp.md#links)). A provider whose remote has no links leaves the call out. Only the SFTP provider has it.
3. **The core gives the OS a target that stays inside the mount.** It turns those names into a path from the link's own folder: one `..` for each folder up to the folder the two paths share, then the names down from there, each written as the mount shows names. The path is never absolute and never climbs above the top of the mount. So a server cannot point an app on this computer at this computer's own files. On SFTP the top of the mount is the server's `/`, so an absolute target keeps its meaning: `/var/www/releases/123/uploads -> /var/www/shared/uploads` shows as `../../shared/uploads`. sshfs does the same with `transform_symlinks`.
4. **A link shows whatever it points to, even nothing.** A link whose target is missing, and links that point at each other, show as links, as on a local disk. An app that follows one gets the OS's own error.
5. **The core treats a link as an item without bytes.**
   - `unlink` removes a link. `rmdir` of a link is `NotAFolder`.
   - A link opens for reading, and a read through it is `NotSupported`. macOS opens a link itself (`O_SYMLINK`) when a copy reads the link's extended attributes, and macFUSE's FSKit backend passes that open on. Refused, it makes `ditto`, and so Finder's copy, fail at the link, and `cp -R` exit with an error (checked on macFUSE 5.5.0, macOS 27.2.1). Opening a link for writing is `NotSupported`.
   - A rename moves a link. A link and a file may replace each other, as `rename(2)` allows. A folder never replaces a link, and a link never replaces a folder.
   - A new file renamed over a link removes the link first, then takes the name as a new file and uploads as one. A link has no bytes for the new file to take, so the new file cannot take its ID the way it takes a file's (decision 0005, choice 9). This is what `sed -i` on a link does on a local disk: the link becomes a file.
   - A link gets no picture, and setting its time changes nothing. A remote copy of a folder that holds a link is not eligible, so the caller copies the way the OS does.
6. **A mount never makes a link.** `symlink` and `link` are refused: `EPERM` on Linux and `ENOTSUP` on macOS.

## Why

**This is what every other client does.** sshfs asks the server for a path's own attributes (`LSTAT`) unless the user mounts it with `follow_symlinks`, and its `unlink` sends `REMOVE` for the link itself. It turns an absolute target into a relative one (`transform_symlinks`), or refuses it (`contain_symlinks`), so a server cannot point the client at the client's own files. A local disk's `rm -r` removes a link, never what it points to.

**macFUSE's FSKit backend serves links.** A test filesystem built on macFUSE 5.5.0's libfuse 3 on macOS 27.2.1 showed `rel/link -> ../real`, read through it, and on `rm -r rel` sent `unlink(link)`, then `rmdir(rel)`. The file in `real` stayed. The same test showed why rule 3 is needed: a link to `/etc` resolved on the Mac itself.

**The loss is real and has no undo.** A deploy server often holds `/var/www/releases/123/uploads -> /var/www/shared/uploads`. Deleting an old release through a mount that follows the link removes the shared uploads. SFTP has no trash.

**A listing already says which entries are links.** An SFTP listing gives each entry's own attributes, so listing a link costs no request of its own, and a recursive delete unlinks a link without walking into what it points to.

## Rejected

- **Refuse a remove whose path crosses a link.** This also refuses ordinary deletes under prefix links, such as `/tmp` on a Mac server or `/home` on FreeBSD, and no other client does it.
- **Hide links to folders on a mount that takes writes.** Users lose every folder they reach through a link.
- **Pass the target on as the server holds it.** An absolute target would resolve on this computer, as `/etc` did in the test.
- **Refuse an absolute target or a `..`, as sshfs's `contain_symlinks` does.** Absolute targets are the common case on servers, as in the deploy layout above. On SFTP the top of the mount is the server's `/`, so the core can keep their meaning and still keep them inside the mount.
- **Let the provider write the relative path.** Each provider would need its own rule to keep targets inside the mount. The core has one, and it can check it: it knows the link's folder and how the mount writes names.
- **Carry the target in `Attributes`.** Every provider and many tests build `Attributes`, and only one provider has links. A provider call with a default changes only that provider. The cost is a request to the remote for each `readlink`, as in sshfs without its cache.

## What follows

- A link's size is what the remote reports: the length of the target the remote holds. The target the core gives can be longer or shorter. Programs that read a link grow their buffer when it is too small.
- The core keeps no target. Each `readlink` asks the provider, and the Linux kernel asks each time a path crosses the link.
- The helper's `identify` and `thumbnail` never follow a link: a path through a link is `NotAFolder`. The window should resolve a mount path before it asks, as the OS does.
- A copy that keeps links, such as `cp -R` out of the mount, carries a link's relative target to the copy, where it resolves on this computer's disk, as with a copy out of sshfs. A copy into a mount fails at a link, because a mount never makes one.
- SMB is #833. A Samba server follows a link for an SMB2 client without POSIX extensions, and shows it as a plain folder. #833 shows the links the server reports and says what happens on a server that cannot.
- A provider whose remote has links implements `read_link` and reports `Kind::Link`. It needs no change in the core.
- Not checked: SFTP servers other than OpenSSH and the one in the tests, and Finder on a real mount. The tests cover the core, both adapters on a real mount, and the SFTP provider against OpenSSH.
