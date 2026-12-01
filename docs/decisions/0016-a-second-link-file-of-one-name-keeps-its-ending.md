# 0016: A second link file of one name keeps its ending

**Status:** accepted; [0017](0017-an-item-keeps-its-shown-name-while-the-name-is-held.md) removes the batch-move limit in "What follows": an item keeps its mark while its name is held
**Date:** 2026-11-30
**Issue:** #794 (epic #368)

## Decision

When items in one folder share a name, the core puts a later item's ` (2)` before an ending the provider names for that item, not before the last extension. The Google Drive provider names a link file's `.{type}.html` ending ([decision 0003](0003-gdrive-link-files.md)). So the second Google Doc `Notes` in a folder shows as `Notes (2).document.html`. A move of it under that name keeps it a Google Doc, from Marlin and from Finder, and so does a copy through Marlin's paste. Drive stores the name `Notes (2)`.

This settles the duplicate link file that [decision 0009](0009-window-on-mount-paths.md) left open in "Not settled here". The other half of that item, a Drive folder moved between My Drive and a shared drive, stays open.

1. **The provider names the ending.** `Provider::name_ending` returns the end of an item's name that the provider adds to the remote's own name. It makes no remote call. A provider that shows the remote's own names leaves it out, and the mark goes before the last extension. Only Google Drive names one.
2. **The core keeps one rule for every mark.** The ending moves only where the mark goes. Items take names in item-ID order, a name only one item holds is kept, and a taken mark moves on to ` (3)`, ` (4)`. So a Doc already named `Notes (2)` shows as `Notes (2).document.html`, and the second `Notes` Doc beside it shows as `Notes (3).document.html`. When a plain file named `Notes.document.html` is the item that gets a mark, the mark goes before `.html`, as for any file: `Notes.document (2).html`.
3. **The mark becomes part of the name on Drive when the item moves.** This is the core's rule for every mark it adds ([Mount core](../mount-core.md#rules-the-core-keeps)): moving `a (2).txt`, the second of two remote `a.txt`, to another folder names it `a (2).txt` on the remote. So moving `Notes (2).document.html` to another folder names it `Notes (2)` on Drive, and a copy through Marlin's paste gets the same name.

## Why

**Duplicate names are common in Drive.** Every new Doc starts as "Untitled document". Before this change, the second one could not be moved or copied to another folder under its shown name: the provider answered "not supported", because the name drops the `.document.html` ending that tells it the item is a Doc. Marlin's paste does not fall back to a filesystem copy after that error, because the copy would turn the Doc into a plain web page (#682). So the item failed.

**The provider cannot take the old name.** Drive stores a link file's name without the ending. A Doc moved as `Notes.document (2).html` would come back from Drive under another name: `Notes.document.html`, or `Notes (2).document.html`. After a rename, the OS expects the item under the name it asked for.

**Finder and every other app see the names the core shows.** Only a shown name that keeps the ending lets all of them move the Doc.

**Marlin's paste already names a link file this way.** Keep Both names a Doc's copy `Notes (2).document.html` (#682). The core now shows a second Doc the same way.

## Rejected

- **Marlin's paste names a link file's copy by the Doc's own name**, `Notes.document.html`. Finder and every other app would still fail, and Marlin's window and the mount would name one Doc two ways.
- **The provider takes `Notes.document (2).html` and stores `Notes (2)` or `Notes`.** The item would then show under a name other than the one the OS asked for, as "Why" says.
- **A mark before the last two extensions of every `.html` file.** A plain file such as `report.final.html` would show as `report (2).final.html`. The core cannot tell a link file from a plain file by its name.
- **A field on `Item` for the ending.** Every provider and many tests build items, and only Drive needs it. A provider call with a default changes only Drive.

## What follows

- Marlin stores provider addresses, not mount paths (0009, choice 2), so no saved value holds a second Doc's shown name.
- Keep Both of `Notes (2).document.html` names the copy `Notes (2) (2).document.html`, as Keep Both of `a (2).txt` names it `a (2) (2).txt`. `drive_link_name` in `src-tauri/src/fs_utils.rs` splits a link file's name at its `.<type>.html` ending, so the mark stays with the name before it.
- A copy that Finder or another app makes is a plain web page. No call an OS sends to a mount copies on the remote, so the app reads the page and writes a new file. Only Marlin's paste copies a Doc on Drive, through the helper (0009, choice 7). A move inside the mount, by any app, is a rename, and it keeps the Doc.
- A new provider whose names carry an ending of its own implements `name_ending`, and needs no change in the core.
- Duplicate Docs can now be moved, so they meet a limit plain duplicates already had: the core works its marks out again at each listing, so a move of several items of one name, one path after another, can name a different item once the first has moved (#814).
- Not checked: a move in Finder on a real Google account. The tests cover the core and the provider against a fake Google, and a Finder move inside one mount is the same rename.
