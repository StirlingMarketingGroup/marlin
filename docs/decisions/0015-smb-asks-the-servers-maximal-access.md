# 0015: SMB asks the server's maximal access

**Status:** accepted
**Date:** 2026-11-30
**Issue:** #790 (epic #368)

## Decision

The SMB provider answers the core's question from [decision 0014](0014-the-core-asks-once-whether-a-folder-takes-new-files.md), "may the account add an item to this folder?", with the server's own answer: the account's maximal access to the folder. `marlin-smb` reads it with Samba's `smbcacls` program. A mask without `FILE_ADD_FILE` (`0x2`) is "no".

1. **The server's mask decides.** `marlin-smb` runs `smbcacls //host/share path -x --numeric`. The sign-in goes on descriptor 3, as `smbclient` gets it, so it is never an argument. A mask without `FILE_ADD_FILE` is "access denied", and the core refuses the new file. A mask with it is "yes".
2. **Only a mask says no.** When `smbcacls` prints no mask, the provider answers "yes": the account may not read the folder's security descriptor, the folder is gone, the share refuses the account, or the server does not report maximal access. The new file is made, and its upload gets the server's answer ([decision 0008](0008-read-only-files.md), choice 5).
3. **A refused sign-in and a server out of reach stay errors.** The core then makes the file, keeps nothing, and asks again at the next new file, and the mount's health counts the failure. `smbcacls` prints the same `cli_full_connection failed!` line for a refused sign-in, a refused share, and a server out of reach. So `marlin-smb` then runs `list_shares`, as it does after a refusal from libsmbclient, and takes its answer for those two cases.
4. **A server on a port other than 445 needs Samba 4.23.** `smbcacls` has no port option. Samba 4.23 points it at a port with `client smb transports`. Before 4.23 its client dials only ports 445 and 139, and it stops at once on that option. So with an older Samba, a folder on a server on another port is never refused ahead, and its upload decides.
5. **The list of shares is always read-only.** The top of an SMB mount is marked read-only and shows as 0500, as the top of a Google Drive mount does ([decision 0011](0011-read-only-folders.md), choice 8). A mount cannot make a share.
6. **`smbcacls` is required beside `smbclient`.** Homebrew's `samba` and the `smbclient` package of Debian and Ubuntu install both. A missing one is `SMB_LIBRARY_MISSING`, with a text that names both and says how to install them.

## Why

**Only the maximal access gives the server's own answer.** We checked against Samba 4.23.4 (Homebrew) on 2026-11-26 and 2026-11-29, and against Samba 4.17.12 (Debian 12) on port 445 on 2026-11-29. The server had a share with `read only = yes`, a folder with mode 0555, and a writable folder.

| Way to learn access                          | 0555 folder                    | Folder of a read-only share                     | Writable folder |
| -------------------------------------------- | ------------------------------ | ----------------------------------------------- | --------------- |
| The listing                                  | nothing                        | nothing                                         | nothing         |
| Security descriptor (`system.nt_sec_desc.*`) | owner entry `0x1200a9`, no add | `0x1f01ff`, full access: wrong                  | `0x1f01ff`      |
| The share's read-only flag (statvfs)         | not set                        | not set: wrong                                  | not set         |
| Open for write data                          | opened: wrong                  | opened: wrong                                   | opened          |
| Maximal access (`smbcacls -x`)               | `0x1700a9`, no `0x2`           | `0xc00a9` (4.23) or `0x1f00a9` (4.17), no `0x2` | `0x1f01ff`      |

**libsmbclient cannot ask for the maximal access.** The `smbcacls` program can. Each run is a new process and a new SMB session: about 140 ms on loopback. The core asks once per folder a minute, and only at a new file (0014), so a listing sends no more requests than before.

**A folder `smbcacls` cannot read is not a broken server.** The core reads any error but "access denied" and "not supported" as "could not tell", and the helper counts `Other` and `Offline` against the mount's health. A folder whose descriptor the account may not read would then fail every new file's question and count against the mount. With "yes", the file is made, its upload gets the server's answer, and the core keeps the answer for a minute.

**A refused share is not a refused sign-in.** A sign-in refused for good is never sent again ([SMB mount provider](../mount-smb.md#the-sign-in)), so the provider must not read a refused share as one. On a Mac, a LAN host that is turned off can also look like "access denied". `list_shares` signs in without opening a share and tells the three apart, as it does for libsmbclient's calls.

## Rejected

- **The security descriptor.** It shows full access on a share the account may only read, and it needs the account's SIDs and groups, which libsmbclient does not give.
- **The share's read-only flag, and an open for write data.** Samba 4.23 left the flag unset on a read-only share, and it opened both refused folders for writing.
- **Making and removing an empty file, as SFTP does.** It is a write that another client can see, and a folder that takes files but refuses removes keeps it. SMB has an exact answer that writes nothing.
- **Asking about every folder in a listing.** One process and one session per folder: a listing of 2,000 folders would take minutes.
- **Reading a refused `smbcacls` connection as a refused sign-in.** A refused share, or a Mac's turned-off host, would lock the account out of every later call.

## What follows

- On a computer with Samba before 4.23, such as Debian 12 (4.17) or Ubuntu 24.04 (4.19), a server on a port other than 445 is never asked: a new file in a folder the account may not write in fails only at its upload.
- `cargo test -p marlin-smb` checks the "no" against Samba 4.23 on a Mac. Under `test-in-docker.sh`, Debian 12's Samba cannot reach the test server's port, so the same tests check the "yes" it falls back to.
- Not checked: Windows servers, a NAS, and servers that do not report the maximal access.
