# 0014: The core asks the remote once whether a folder takes new files

**Status:** accepted; SMB's answer is in [0015](0015-smb-asks-the-servers-maximal-access.md)
**Date:** 2026-11-29
**Issue:** #784 (epic #368)

## Decision

Before the core makes the first new file in a folder, it asks the provider whether the account may add an item there, and keeps the answer for a minute. A "no" fails the new file with "access denied" (`EACCES`) at once, and nothing is spooled. This changes choice 3 of [decision 0005](0005-mount-writes.md), "creating a file makes no provider call", and reverses one option that [decision 0011](0011-read-only-folders.md) rejected, "a provider call that asks the remote at each new file": the core now asks once per folder, not at each file.

1. **One question per folder, kept for a minute.** The core asks the provider's `ask_may_add` at the first new file in a folder, and at the first new file renamed or moved into it. It keeps the answer on the folder's node for `may_add_ttl`, 60 seconds by default. A new file in that folder within the minute asks nothing. A folder this mount just made counts as a "yes", so a copy of a tree asks nothing about the folders it makes. A refresh of the mount drops the answer, as it drops every other answer the core holds.
2. **The question comes after the checks 0011 makes.** The core first checks the provider's own rules (`check_new_item`), then the folder's read-only mark. A folder that either refuses fails with no question.
3. **Only a "no" refuses.** The provider says "no" with "access denied" or "not supported": the two answers that also stop an upload for good (0008, choice 5). A read-only disk often gives the second. The core refuses the new file with "access denied" and keeps the "no". Any other failure, such as a remote out of reach or a call past its time limit, means the provider could not tell. The core then makes the file, keeps nothing, and asks again at the next new file. The upload gets the remote's answer ([decision 0008](0008-read-only-files.md), choice 5).
4. **Finder's own files ask nothing.** A name that stays on this computer (0005, choice 14) skips the question, as it skips the mark.
5. **The mode does not follow the answer.** A folder that answered "no" but has no mark still shows as 0700. The OS hears "permission denied" at the create, as on sshfs and on macOS's own network volumes.
6. **Each provider decides how to answer.**
   - A provider whose listings mark every folder the account may not add to leaves the call out, and it answers "yes" with no request. Google Drive does this: its mark comes from `canAddChildren` (0011, choice 8).
   - SFTP makes an empty file in the folder and removes it. The file is the one an upload of a new file starts with: a new `.marlin-…` name, opened with create and exclusive. "Permission denied" from the server is "no", and so is the generic failure OpenSSH sends for a read-only disk, such as `/` on macOS. The upload's own open would get the same answer. A folder whose server refuses the remove, as an upload-only inbox does, keeps that one file, and the provider answers "yes" for it from then on without asking.
   - SMB will read the server's maximal access for the folder (#790).

## Why

**Brian asked for the standard behavior.** On sshfs and on macOS's own network volumes, the server decides, and a copy into a folder the account cannot write in fails at once with "permission denied". Brian was given three options for #784: judge from the folder's mode, ask the server once per folder, or leave it as it was. He had no preference and deferred to the standard. Asking the server is the only option that matches it.

**SFTP and SMB listings do not say whether the server will take a new file.**

- **SFTP** gives a folder's mode, owner, and group. The mode is not the answer: an access list (macOS, or ZFS with NFSv4 lists, as on TrueNAS) can grant more than the mode shows. A FUSE mount on the server without `default_permissions`, such as an rclone mount, ignores the mode. The mode also needs the account's own uid, which SFTP does not give. The owner of the start folder is only a guess, and inside a chroot the server cannot name the account at all.
- **SMB** listings carry no access at all. On Samba 4.23, the security descriptor showed full access on every folder of a share the account may only read, and an open for writing succeeded on a folder with mode 0555. Only the server's maximal access gave the right answer (#790).

So neither provider can set 0011's mark from a listing without being wrong in one direction.

**One question per folder costs little.** A new file in a folder the core asked about within the minute costs nothing. An app that saves every few seconds asks once a minute. 0011 rejected a question at each new file, because on Google Drive each request takes a quarter to half a second, and every save would wait for one.

**Rights can change within the minute.** A folder that loses the right after a "yes" is caught by the upload, which stops and waits for the user (0008, choice 5). A folder that gains the right after a "no" takes new files after the next question, at most a minute later, or at once after a refresh.

**SFTP's question is a write.** SFTP has no request that asks whether the account may add to a folder, so an empty file that is made and removed is the only exact answer. It uses the same name pattern and the same open as an upload's first step, and the upload makes the same kind of file in the same folder seconds later. Another client can see the empty `.marlin-` file from the create until the server takes the remove. When the connection is lost between the open and the remove, the file stays until the provider's next upload removes it, as with an upload's own temporary file. A server that takes new files but refuses removes keeps the file for good, so the provider asks such a folder only once.

**The question waits like a listing.** `create` already lists the folder under the mount's change lock when its held listing is old. The question runs at the same point, so a remote out of reach holds a new file up to the call limit, 30 seconds, as that listing already does.

## Rejected

- **Judging an SFTP folder from its mode.** It refuses files the server would take, on servers with access lists and on FUSE mounts, and it cannot tell who the account is inside a chroot.
- **Reading an SMB folder's security descriptor.** It misses a share the account may only read, and it needs the account's SIDs and groups, which libsmbclient does not give.
- **Asking at each new file.** A round trip per save, as 0011 says.
- **Asking about every folder in a listing.** SFTP would write into every folder it lists, and SMB would make a listing of many folders seconds slower.
- **Showing a folder that answered "no" as 0500.** On Linux the kernel would then also refuse renames and removes in it for a normal user. The right to add and the right to remove differ on servers with access lists, so the kernel would refuse what the server allows.
- **Checking only at upload.** A copy into such a folder looks done, and the upload is refused two seconds later.

## What follows

- Choice 3 of 0005 now has one exception: the first new file in a folder asks this question. The status lines of 0005 and 0011 point here.
- A provider opts in by answering `true` from `asks_may_add` and implementing `ask_may_add`. It needs no change in the core or the adapters. #790 adds SMB's answer.
- A folder that loses or gains the right is seen within a minute, or at once after a refresh of the mount. An SFTP folder that kept its question's file is the exception: the provider no longer asks about it, and a lost right is caught at upload.
- Not checked: SFTP servers other than OpenSSH, and Finder's and other apps' handling of "permission denied" at a create, which 0011 already relies on.
