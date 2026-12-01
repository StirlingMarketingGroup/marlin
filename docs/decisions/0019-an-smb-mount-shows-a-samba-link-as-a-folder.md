# 0019: An SMB mount shows a Samba link as a folder

**Status:** accepted
**Date:** 2026-11-30
**Issue:** #833 (epic #368)

## Decision

An SMB mount of a Samba share shows a link as what it points to, under its own name: a link to a folder shows as a folder, and a link to a file as a file. Samba answers a client without POSIX extensions with the target's attributes and no mark that the item is a link, and libsmbclient, the library Marlin uses for SMB, reports none even with POSIX extensions turned on. So the core's links ([decision 0018](0018-a-mount-shows-a-link-as-a-link.md)) never reach an SMB mount of a Samba server. This settles the Samba case that decision 0018 left to #833.

1. **The mount shows what macOS's own SMB client shows.** `mount_smbfs` shows a Samba link to a folder as a plain folder, and so does Marlin.
2. **A recursive delete through a link to a folder can empty the folder it points to.** The OS walks into the folder the mount shows, and Samba can follow the link for each delete, as Debian's Samba 4.17.12 does. Nothing in the mount can stop this, because nothing in the mount knows the folder is a link. [SMB mount provider](../mount-smb.md#links) says so, and says what a server's admin can set.
3. **The server's admin can stop it.** With `follow symlinks = no` on a share, Samba leaves links out of listings and refuses a read or a delete through them.
4. **A Windows server is another case.** Its listings mark a link as a reparse point. Showing those as links is #838.

## Why

**Samba follows a link for the client.** With its defaults (`follow symlinks = yes`, `wide links = no`), Samba follows a link inside the share and reports the target's attributes. Checked on 2026-11-30 against Debian's Samba 4.17.12 in Docker, with `smbclient -m SMB3`: the share's `rel/link -> ../real` lists as a folder, `rel\link\photo.jpg` reads, `del rel\link\photo.jpg` removes `real/photo.jpg`, and `deltree rel` removes `rel` and empties `real`. Homebrew's Samba 4.23.4 on macOS lists the link as a folder (`allinfo`: `attributes: D (10)`) and refuses an open through it with `NT_STATUS_OBJECT_PATH_NOT_FOUND`.

**What the clients see.**

- libsmbclient 4.23.4 reports the link to a folder as a folder (attributes `0x10`), and a link to a file as a file (`0x80`), in `smbc_getFunctionReaddirPlus`, the call `marlin-smb` makes through pavao, and in `smbc_getFunctionReaddirPlus2` and `smbc_stat`. It does so with `smbc_setOptionPosixExtensions` off and on, and with `smb3 unix extensions = yes` in its own config. Checked with a C program against Samba 4.23.4.
- `smbclient` in its `posix` mode lists the link as a reparse point, but its `readlink` answers `NT_STATUS_OBJECT_NAME_NOT_FOUND`.
- macOS's own SMB client (`mount_smbfs`, macOS 27.2.1) shows the link as a plain folder.

**`follow symlinks = no` protects the target.** Checked against the same Debian Samba: the listing leaves the link out, a read and a delete through it fail, and `real/photo.jpg` stays. A client then cannot remove a folder that holds such a link: `deltree` answers `NT_STATUS_DIRECTORY_NOT_EMPTY`. `wide links = no`, the default, did not help: it covers only links that point outside the share.

## Rejected

- **List every folder through `smbclient` in its `posix` mode.** Marlin would start a process for each listing and parse its text output. The tested `smbclient` marked the link as a reparse point, but its `readlink` failed, so Marlin would still lack the target the core needs. It also needs SMB3 POSIX extensions on the server.
- **SMB1 Unix extensions**, which do report links. Samba 4.11 and later turn SMB1 off by default.
- **Guess a link from other data**, such as a folder whose file ID matches another folder's, or an 8.3 name that does not match its long name. Neither tells a link from a real folder on every server.
- **Refuse deletes inside a folder** the mount cannot be sure of. Every folder on a Samba share would be such a folder.

## What follows

- On Debian's Samba 4.17.12, a recursive delete through a link to a folder empties the folder it points to. A server's admin stops it with `follow symlinks = no`.
- A libsmbclient that reports links to a POSIX client would let a later branch show Samba links as links by 0018's rules, with no change to the core.
- Windows servers are #838.
- Not checked: Windows as a client, a delete through a real Marlin SMB mount, a delete through a link on Samba on macOS, Samba other than Debian's 4.17.12 and Homebrew's 4.23.4, libsmbclient other than 4.23.4, and what a recursive delete does to the link itself at its end.
