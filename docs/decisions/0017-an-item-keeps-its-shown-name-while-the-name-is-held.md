# 0017: An item keeps its shown name while the name is held

**Status:** accepted
**Date:** 2026-11-30
**Issue:** #814 (epic #368)

## Decision

When items in one folder share a name, an item keeps the name the mount showed it under, marks included, while something may still name it by that name: the folder's listing that the core holds, or the OS. A mark never moves to another item while either holds the item that had it, unless a new file takes that name. Only the other items take names by the core's other rules: a name that occurs once and is still free is kept, and the rest take the first free mark in item-ID order.

1. **The core's listing holds the names it showed.** When the core builds a folder's listing again while it still holds the old one, each item still in the folder keeps the name the old listing showed it under. This covers a change this mount makes and a listing past its time limit. A program that read the listing, such as a shell that removes several paths one after another, finds each item under the name it read.
2. **The OS holds an item while its node lives.** A node lives while the OS holds a lookup or a handle on it, or while its bytes are in the spool ([decision 0002](0002-node-ids-follow-lookup-counts.md)). The node records where the mount last showed its item: the folder, the name, and the item's remote name then. That name comes over the listing's, because the OS can hold it after the core drops the listing. A listing past its 5-second time limit stays cached. The core drops it at a refresh, when a change of the folder fails, when a new file leaves (item 6), when the cache is full ([Mount core](../mount-core.md#rules-the-core-keeps), "Listing cache"), and, on a provider whose ids are paths, when a path at or above the folder changes.
3. **The name must still be the item's own.** Each holder keeps a name only while the item's remote name is the one it showed that name for. An item renamed since, by this mount or another client, takes a name afresh.
4. **Names are taken in this order:** a new file's name, then the names the core's listing and the OS hold, then the free names that occur once, then marks in item-ID order ([Mount core](../mount-core.md#rules-the-core-keeps), "New files").
5. **A rename gives the moved item its new name.** Before the core builds the listings of the two folders again, it sets the moved node's place to the new name, and the destination's listing keeps no old name for the moved item. So the item shows under the name it was given, also when no node holds it.
6. **A new file that leaves drops the folder's listing** when a remote item had shown under a mark because of it. The next listing is built from the names the OS holds, so the remote item keeps its mark while the OS holds it.

## Why

**The OS names items by the marks it saw.** Finder, Marlin's own paste and delete, `mv`, and `rm` act on one path after another. The core used to work the marks out again from scratch each time it built a listing. So after this mount moved or removed one duplicate, the others took new marks at once, and the next path reached another item (#814):

- Of three `a.txt` shown as `a.txt`, `a (2).txt`, and `a (3).txt`, a move of `a.txt` gave the third item the name `a (2).txt`. The next move, of `a (2).txt`, moved the third item, which the user had not selected.
- A delete of `a.txt`, then of `a (2).txt`, trashed the third item.
- A move of `a (2).txt`, then of `a (3).txt`, failed the second one: that name was gone.

Duplicate names are common on Google Drive, where every new Doc starts as "Untitled document", and a second Doc of one name can be moved since [decision 0016](0016-a-second-link-file-of-one-name-keeps-its-ending.md).

**Two holders, because neither covers the other.** The kernel keeps the names it looked up and sends its calls by name, so a node that lives is the span in which its name must not move. But a program can act on names it read from a listing without looking any of them up first. `rm` of two paths looks up the second only after it removes the first (GNU `rm` on Linux, in the mount tests). For those names, the listing the core holds is the only record.

## Rejected

- **Marlin's paste moves the selected items by their Drive IDs.** The paste would read each item's ID before the first move and find its current path before each one. That fixes Marlin's paste only. Marlin's delete, Finder, a shell, and every other app would still reach the wrong item, and each command that acts on several paths would need its own fix.
- **Only the OS's lookups hold names.** A shell's `rm` of several paths looks up the second path only after it removes the first, so it would reach the wrong item.
- **Read a held name as the item's remote name with a mark.** A name such as `report (2).pdf` reads as a mark of `report.pdf`, so an item another client renamed from the one to the other would keep its old name. Each holder records the remote name instead.
- **Marks stay fixed for a time after a change.** A paste of many items can outlast any time limit, and the OS holds names for longer.
- **Rename duplicates on the remote, so every name is unique.** That changes the user's files, on Drive and in every other app that reads them.

## What follows

- A mark can outlive its duplicate. When the other items of one name leave a folder, the item left keeps its mark, as in `a (2).txt`, while the core holds the folder's listing or the item's node lives. Once neither does, the next listing the core builds shows it as `a.txt`. A refresh drops the listings but not the nodes. On Linux the kernel can hold a node for a long time.
- While a lone `a (2).txt` keeps its mark, a rename of another item onto `a.txt` fails with "already exists": the lone item still holds the remote name `a.txt` ([Mount core](../mount-core.md#rules-the-core-keeps), "A rename onto a name that another item holds on the remote"). A new file or a copy named `a.txt` there is made, though: Drive then holds two `a.txt` again, and each keeps the name the mount showed while that name is held.
- An item another client adds under a name a held item keeps gets a mark of its own, as in `a (2) (2).txt`.
- An item another client renames, such as `report (2).pdf` to `report.pdf`, shows its new name at the next listing, also after a refresh.
- A spool file's record holds the place's folder and name, not the remote name. So a spooled item put back from an earlier run holds no name through its node until the mount shows it again.
- An item that neither holder holds can take a new mark when a duplicate comes or goes. A path saved before both holders let go of its name can then reach another item.
- A new file that leaves after it pushed a remote item to a mark costs one extra listing request.
- The tests drive the core, and a mount through the kernel on Linux, with renames after a listing and one `rm` of two paths. The same mount test, and a Finder test that moves two of three items of one name in one command while its window shows the folder, run on macOS in `test-on-mac.sh`. Not checked when this record was written: the macOS run, which takes Finder's focus; Finder's batch delete; and either one on a real Google account.
