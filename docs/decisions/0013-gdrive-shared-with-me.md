# 0013: A Google Drive mount shows Shared with me, each item in one place

**Status:** accepted
**Date:** 2026-11-29
**Issue:** #701 (epic #368)

## Decision

A Google Drive mount has a third top folder, `Shared with me`, beside `My Drive` and `Shared drives`. It holds the items shared with the account that the mount shows nowhere else. [Decision 0009](0009-window-on-mount-paths.md), choice 6, put the folder in the mount. This record says which items it lists, so that no folder is reachable through two parents ([decision 0003](0003-gdrive-link-files.md)).

1. **The test reads one listing.** The folder lists what Google gives for `sharedWithMe = true and trashed = false`, items in shared drives included, and keeps each item for which Google names no parent. Google names only the parents the account can see. An item with a parent is shown through that parent: in My Drive, in a shared drive the account is a member of, or inside another shared folder.
2. **An item keeps its drive.** An item in a shared drive has the item ID `{drive}/{file}`, whether or not the account is a member of that drive. So a listing of a shared folder from a shared drive names the drive, as every listing in a shared drive does ([Item IDs](../mount-gdrive.md#item-ids)). Any other shared item has its plain file ID.
3. **The folder is the mount's own.** It is read-only, as `Shared drives` is ([decision 0011](0011-read-only-folders.md)): a new file or folder in it fails at once, and nothing at its top can be removed, renamed, or moved in or out. The provider answers "access denied" and sends Google nothing. Inside a shared folder, Google's own answer decides, as everywhere else ([decision 0008](0008-read-only-files.md), [decision 0011](0011-read-only-folders.md)).
4. **`locate` follows the same rule.** It walks an item's parents up. A walk that runs out of parents the account can see, before it reaches the top of My Drive or of a shared drive, ends under `Shared with me`, with the last item it reached at the top. The core looks for that item in its own listing of `Shared with me`, and answers no place when the listing does not have it.

## Why

**Google's own list shows some items twice.** Drive's "Shared with me" lists each item shared with the account, wherever it is. On the account below, it also listed files inside a shared folder that were shared on their own, and items in the account's own My Drive. An item in a shared drive the account is a member of can be shared on its own too. The core ties a node to one item ID, and FUSE does not allow a folder in two places, so the mount shows each item in one place only.

**"No parent" picks out the items that have no other place, at no extra cost.** The test reads one field of the listing that the folder needs anyway. A one-time read-only probe checked it on 2026-11-29, on Brian's Workspace account, a member of 2 shared drives:

- Google listed 208 items as shared with the account, 8 of them only when the request includes items in shared drives. 166 had no parent the account can see: 158 from other people's My Drive, and the 8 from a shared drive the account is not a member of.
- The other 42 had a parent. A walk up from each, as `locate` walks, reached the top of the account's My Drive for 36 and an item of the same list with no parent for 6. None ended anywhere else, and Google refused no parent. So each of the 42 has a place through its parent, and the test hid none.
- The listing was one page and took 1.3 seconds.

**A shared drive the account is not a member of can still be named.** On the same account, the one shared folder from such a drive listed 15 items in each of three ways: naming the drive (`corpora=drive` with `driveId`), the default, and `allDrives`. Google answered `drives.get` of that drive with 404. The provider lists every folder of a shared drive by naming the drive, because Google promises a full listing only then. So the ID keeps the drive (choice 2).

**A read-only top (choice 3).** The top of `Shared with me` is not a Drive folder, and the account cannot see the parent of an item there. A move in or out would need a parent to add or to remove. A remove would trash another user's item, which Google usually refuses. Drive's own "Remove" from Shared with me only hides an item, and the API has no call for that. A rename in place needs no parent, but the core sends it as a move from the folder to itself, and the provider refuses every change there, as in `Shared drives`.

## Rejected

- **List every item Google lists.** A file shared on its own inside a shared folder would show twice: at the top and in its folder. So would an item in a shared drive the account is a member of, or in its own My Drive.
- **Leave out only the items in shared drives the account is a member of.** A file shared on its own inside a shared folder would still show twice.
- **Walk each item's parents up at every listing, and show an item at the top when no walk reaches a place the mount shows.** It would also cover an item whose parent the account can see but that the mount shows nowhere (see "What follows"). It costs one request for each folder above each item with a parent, at every listing of `Shared with me`, and `locate` would then need to know which items Google lists as shared. The probe found no such item among 42.
- **Give an item from a shared drive the account is not a member of a plain ID,** and list its folder without naming the drive, as Marlin's `gdrive://` view does (`list_folder_by_id` in `src-tauri/src/locations/gdrive/provider.rs`). Google's guide says that listing covers "files that the user has accessed". Naming the drive worked on a real account, and it is the listing Google promises in full.
- **Show a shared folder as a link file** ([decision 0003](0003-gdrive-link-files.md)). It would open only in the browser, which choice 6 of 0009 rejected.
- **Show "Starred" and "Recent" as folders.** Each item there also sits in its own parent, so it would have two places ([decision 0009](0009-window-on-mount-paths.md), choice 6).

## What follows

- **An item whose parent the account can see, but that the mount shows nowhere, shows nowhere.** For example, a file shared with the account inside a folder it can open only through a link, if Google names such a parent. `locate` of it answers no place. The probe found none on one account. If one turns up, the walk under "Rejected" is the fix.
- **A file at the top of `Shared with me` can be saved only in place.** The folder takes no new file, so an app that saves by writing a new file beside the file and renaming it over is refused, as in a view-only folder ("Why" in [decision 0011](0011-read-only-folders.md)). An app that writes the file's bytes in place succeeds when the account may edit the file. Most shared items are link files, which take no bytes at all: 139 of the 166 at the top on the account above.
- **An item moves when its parents change.** When the owner shares the folder above an item, or the item gets a parent in the account's My Drive, the next listing shows it in that folder and no longer at the top of `Shared with me`.
- **#689** maps `Shared with me` addresses to this folder, and **#690** moves Google Drive onto the mount in Marlin's window.
- **Untested:** a `Shared with me` of more than one page on a real account; an account that is a member of no shared drive; a folder from a shared drive the account is not a member of other than the one above; whether Google lists as shared an item the account opened only through a link.
