use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{
    Attributes, Item, ItemId, Kind, Progress, Provider, Revision, Space, Thumbnail, VfsError,
};

struct Stored {
    item: Item,
    parent: Option<ItemId>,
    contents: Vec<u8>,
    /// The target names of a link, from the top of the mount down. Empty for anything else.
    link: Vec<String>,
    thumbnail: Option<Thumbnail>,
    /// A folder that takes no new item ([`MemoryProvider::refuse_new_items`]).
    takes_nothing_new: bool,
}

struct Inner {
    stored: Vec<Stored>,
    added: u64,
    /// Goes up on every byte change, and becomes `rev-{n}`.
    revisions: u64,
    delay: Duration,
    upload_delay: Duration,
    error: Option<VfsError>,
    in_flight: usize,
    peak: usize,
    calls: usize,
    uploads: usize,
    rename_changes_ids: bool,
    hide_revisions: bool,
    /// `asks_may_add` is true, and `ask_may_add` answers from the folder's read-only mark.
    answer_may_add: bool,
    /// Folders show no read-only mark in `item` and `list`: a remote whose listings say nothing about adding, as SFTP's say nothing.
    hide_folder_marks: bool,
    may_add_asks: usize,
    /// A byte call changes the tree, then never answers.
    lose_answers: bool,
    largest_read: u32,
    /// [`Provider::copy_file`] of this id fails with the error. Every other call answers as usual.
    fail_copy: Option<(ItemId, VfsError)>,
    /// [`Provider::remove`] fails with this error. Every other call answers as usual.
    fail_remove: Option<VfsError>,
    removes: usize,
}

/// A provider that keeps its tree in memory, for tests.
///
/// [`Self::new`] gives ids that stay with their items, as Google Drive's do, and allows two items with one name in a folder and any character in a name. [`Self::with_path_ids`] gives ids that are paths, as SFTP's are: an item's id is its folder's id joined to its name with `/`, a rename changes the ids of the item and of everything inside it, and a folder holds each name once.
///
/// A metadata or read call works out its answer when it starts and returns it after the delay. So a change made while a call waits shows up on the next call, as it would with a real remote. A byte call checks for a failure and changes the tree only when its upload delay ends.
pub struct MemoryProvider {
    inner: Mutex<Inner>,

    /// Ids are paths ([`Provider::ids_are_paths`]).
    paths: bool,
}

/// Counts one provider call as in flight until it is dropped, which also covers a call the caller cancels.
struct InFlight<'a>(&'a Mutex<Inner>);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().in_flight -= 1;
    }
}

impl MemoryProvider {
    /// An empty root folder whose ID is `root`.
    pub fn new() -> Self {
        Self::empty(false)
    }

    /// An empty root folder whose ID is `/`, on a provider whose ids are paths, as SFTP's are: an item's id is its folder's id joined to its name with `/`, a rename changes the ids of the item and of everything inside it, a folder holds each name once, and a path that is removed can be made again.
    pub fn with_path_ids() -> Self {
        Self::empty(true)
    }

    fn empty(paths: bool) -> Self {
        let root = Stored {
            item: Item {
                id: ItemId(if paths { "/" } else { "root" }.to_string()),
                name: String::new(),
                attributes: Attributes {
                    kind: Kind::Folder,
                    size: 0,
                    modified: UNIX_EPOCH,
                    revision: None,
                    read_only: false,
                },
            },
            parent: None,
            contents: Vec::new(),
            link: Vec::new(),
            thumbnail: None,
            takes_nothing_new: false,
        };
        Self {
            paths,
            inner: Mutex::new(Inner {
                stored: vec![root],
                added: 0,
                revisions: 0,
                delay: Duration::ZERO,
                upload_delay: Duration::ZERO,
                error: None,
                in_flight: 0,
                peak: 0,
                calls: 0,
                uploads: 0,
                rename_changes_ids: false,
                hide_revisions: false,
                answer_may_add: false,
                hide_folder_marks: false,
                may_add_asks: 0,
                lose_answers: false,
                largest_read: 0,
                fail_copy: None,
                fail_remove: None,
                removes: 0,
            }),
        }
    }

    /// Adds a folder under `parent` and returns its new ID.
    pub fn add_folder(&self, parent: &ItemId, name: &str) -> ItemId {
        self.add(parent, name, Kind::Folder, &[], &[])
    }

    /// Adds a file under `parent` and returns its new ID.
    pub fn add_file(&self, parent: &ItemId, name: &str, contents: &[u8]) -> ItemId {
        self.add(parent, name, Kind::File, contents, &[])
    }

    /// Adds a link under `parent` that points at `target`, the names from the top of the mount down, and returns its new ID.
    pub fn add_link(&self, parent: &ItemId, name: &str, target: &[&str]) -> ItemId {
        // A remote stores a link as the text of the path it names, and its size is that text's length.
        let text = format!("/{}", target.join("/"));
        self.add(parent, name, Kind::Link, text.as_bytes(), target)
    }

    /// Replaces a file's bytes. Its size follows, its modified time moves forward, and it gets a new revision.
    pub fn write(&self, id: &ItemId, contents: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        let revision = next_revision(&mut inner);
        let stored = inner.stored.iter_mut().find(|stored| stored.item.id == *id);
        let stored = stored.expect("no item has this ID");
        stored.contents = contents.to_vec();
        stored.item.attributes.size = contents.len() as u64;
        stored.item.attributes.modified += Duration::from_secs(1);
        stored.item.attributes.revision = Some(revision);
    }

    /// Moves an item and gives it a new name behind the mount's back. No provider call is counted. Its id stays the same, unless ids are paths: then it and everything inside it get their new paths.
    pub fn remote_rename(&self, id: &ItemId, new_parent: &ItemId, new_name: &str) {
        let mut inner = self.inner.lock().unwrap();
        let stored = inner.stored.iter_mut().find(|stored| stored.item.id == *id);
        let stored = stored.expect("no item has this ID");
        stored.item.name = new_name.to_string();
        stored.parent = Some(new_parent.clone());
        if self.paths {
            rekey(&mut inner.stored, id, &path_of(new_parent, new_name));
        }
    }

    /// While on, models a Google Drive item the account may only view. On a file, `replace_bytes` answers [`VfsError::AccessDenied`]. On a folder, `create_folder`, `create_file`, and `copy_file` in it, and a `rename` that moves an item into it from another folder, answer [`VfsError::AccessDenied`], as Google Drive does for a folder the account may only view. `check_new_item` does not look at the mark: only the remote knows it. `item` and `list` report it. A rename inside the folder is allowed, as Drive allows renaming an item the account may rename.
    pub fn set_read_only(&self, id: &ItemId, on: bool) {
        let mut inner = self.inner.lock().unwrap();
        let stored = inner.stored.iter_mut().find(|stored| stored.item.id == *id);
        let stored = stored.expect("no item has this ID");
        stored.item.attributes.read_only = on;
    }

    /// While on, the folder `folder` takes no new item, as an SMB server's list of shares does: `check_new_item`, `create_folder`, `create_file`, and `copy_file` in it, and a `rename` into it, answer [`VfsError::NotSupported`]. The mark stays with the folder when it is renamed.
    pub fn refuse_new_items(&self, folder: &ItemId, on: bool) {
        let mut inner = self.inner.lock().unwrap();
        let stored = inner
            .stored
            .iter_mut()
            .find(|stored| stored.item.id == *folder);
        let stored = stored.expect("no item has this ID");
        stored.takes_nothing_new = on;
    }

    /// [`Provider::check_new_item`] on the tree `inner`.
    fn check_new(&self, inner: &Inner, folder: &ItemId, name: &str) -> Result<(), VfsError> {
        let takes_nothing_new =
            find(&inner.stored, folder).is_ok_and(|stored| stored.takes_nothing_new);
        if (self.paths && !fits_a_path(name)) || takes_nothing_new {
            return Err(VfsError::NotSupported);
        }
        Ok(())
    }

    /// Whether `folder` can hold a new item named `name`: it is a folder, [`Self::check_new`] allows the name, it is not read-only, and on path ids the path is free.
    fn takes_new_item(&self, inner: &Inner, folder: &ItemId, name: &str) -> Result<(), VfsError> {
        if find(&inner.stored, folder)?.item.attributes.kind != Kind::Folder {
            return Err(VfsError::NotAFolder);
        }
        self.check_new(inner, folder, name)?;
        if find(&inner.stored, folder)?.item.attributes.read_only {
            return Err(VfsError::AccessDenied);
        }
        // A remote whose ids are paths keeps one name per folder.
        if self.paths && find(&inner.stored, &path_of(folder, name)).is_ok() {
            return Err(VfsError::Conflict);
        }
        Ok(())
    }

    /// The picture [`Provider::thumbnail`] answers for the item, or none.
    pub fn set_thumbnail(&self, id: &ItemId, thumbnail: Option<Thumbnail>) {
        let mut inner = self.inner.lock().unwrap();
        let stored = inner.stored.iter_mut().find(|stored| stored.item.id == *id);
        let stored = stored.expect("no item has this ID");
        stored.thumbnail = thumbnail;
    }

    /// Removes one item behind the mount's back, and with ids that are paths everything inside it. No provider call is counted.
    pub fn remote_remove(&self, id: &ItemId) {
        let mut inner = self.inner.lock().unwrap();
        let inside = format!("{}/", id.0);
        inner.stored.retain(|stored| {
            stored.item.id != *id && !(self.paths && stored.item.id.0.starts_with(&inside))
        });
    }

    /// While on, [`Provider::rename`] gives the moved item a fresh id, as Google Drive does for a file moved between My Drive and a shared drive. What a folder holds follows it. Off by default. With ids that are paths it changes nothing: there a rename always gives the new path.
    pub fn rename_changes_ids(&self, on: bool) {
        self.inner.lock().unwrap().rename_changes_ids = on;
    }

    /// While on, `item` and `list` give no revision, as a provider without revisions would. Off by default.
    pub fn hide_revisions(&self, on: bool) {
        self.inner.lock().unwrap().hide_revisions = on;
    }

    /// While on, the core asks `ask_may_add` before the first new file in a folder, and it answers [`VfsError::AccessDenied`] for a folder marked read-only ([`Self::set_read_only`]). While off, as for Google Drive, the core never asks.
    pub fn answer_may_add(&self, on: bool) {
        self.inner.lock().unwrap().answer_may_add = on;
    }

    /// While on, a folder's read-only mark shows in neither `item` nor `list`, so only `ask_may_add` can tell the core.
    pub fn hide_folder_marks(&self, on: bool) {
        self.inner.lock().unwrap().hide_folder_marks = on;
    }

    /// How many times the core asked `ask_may_add`.
    pub fn may_add_asks(&self) -> usize {
        self.inner.lock().unwrap().may_add_asks
    }

    /// While on, a byte call changes the tree as usual and then never answers, as an upload whose answer a crash lost.
    pub fn lose_upload_answers(&self, on: bool) {
        self.inner.lock().unwrap().lose_answers = on;
    }

    /// Makes every later provider call wait this long before it answers. The two byte calls wait for [`Self::set_upload_delay`] instead.
    pub fn set_delay(&self, delay: Duration) {
        self.inner.lock().unwrap().delay = delay;
    }

    /// Makes [`Provider::create_file`] and [`Provider::replace_bytes`] wait this long before they change the tree. [`Self::set_delay`] does not apply to them.
    pub fn set_upload_delay(&self, delay: Duration) {
        self.inner.lock().unwrap().upload_delay = delay;
    }

    /// How many byte calls have started.
    pub fn uploads(&self) -> usize {
        self.inner.lock().unwrap().uploads
    }

    /// While set, every provider call fails with this error.
    pub fn fail_with(&self, error: Option<VfsError>) {
        self.inner.lock().unwrap().error = error;
    }

    /// While set, [`Provider::copy_file`] of the file `id` fails with this error. Every other call answers as usual.
    pub fn fail_copies_of(&self, id: &ItemId, error: Option<VfsError>) {
        self.inner.lock().unwrap().fail_copy = error.map(|error| (id.clone(), error));
    }

    /// While set, [`Provider::remove`] fails with this error. Every other call answers as usual.
    pub fn fail_removes_with(&self, error: Option<VfsError>) {
        self.inner.lock().unwrap().fail_remove = error;
    }

    /// How many [`Provider::remove`] calls reached the tree, those [`Self::fail_removes_with`] failed included.
    pub fn removes(&self) -> usize {
        self.inner.lock().unwrap().removes
    }

    /// How many provider calls are running right now.
    pub fn in_flight(&self) -> usize {
        self.inner.lock().unwrap().in_flight
    }

    /// The most provider calls that have been in flight at once.
    pub fn peak_calls(&self) -> usize {
        self.inner.lock().unwrap().peak
    }

    /// How many provider calls have started.
    pub fn calls(&self) -> usize {
        self.inner.lock().unwrap().calls
    }

    /// The largest `length` any [`Provider::read`] call asked for.
    pub fn largest_read(&self) -> u32 {
        self.inner.lock().unwrap().largest_read
    }

    /// The stored bytes of an item, so a test can check the remote was not changed.
    pub fn contents(&self, id: &ItemId) -> Vec<u8> {
        let inner = self.inner.lock().unwrap();
        find(&inner.stored, id)
            .expect("no item has this ID")
            .contents
            .clone()
    }

    fn add(
        &self,
        parent: &ItemId,
        name: &str,
        kind: Kind,
        contents: &[u8],
        link: &[&str],
    ) -> ItemId {
        let mut inner = self.inner.lock().unwrap();
        let taken = self.paths && find(&inner.stored, &path_of(parent, name)).is_ok();
        assert!(!taken, "a test added a name twice");
        assert!(
            !self.paths || fits_a_path(name),
            "a path cannot hold this name"
        );
        let id = allocate(
            &mut inner,
            Some(parent.clone()),
            name,
            kind,
            contents,
            self.paths,
        )
        .id;
        let added = inner.stored.last_mut().expect("allocate stores the item");
        added.link = link.iter().map(|name| (*name).to_string()).collect();
        id
    }

    /// Runs one provider call: works out the answer now, then returns it after the delay.
    async fn answer<T>(
        &self,
        op: impl FnOnce(&mut Inner) -> Result<T, VfsError>,
    ) -> Result<T, VfsError> {
        let (delay, result) = {
            let mut inner = self.inner.lock().unwrap();
            inner.in_flight += 1;
            inner.calls += 1;
            inner.peak = inner.peak.max(inner.in_flight);
            let error = inner.error.clone();
            let result = match error {
                Some(error) => Err(error),
                None => op(&mut inner),
            };
            (inner.delay, result)
        };
        let _in_flight = InFlight(&self.inner);
        tokio::time::sleep(delay).await;
        result
    }

    /// Counts the call now, waits the upload delay, then checks `fail_with` and changes the tree. An upload changes the remote only when its last byte lands, so a call dropped while it waits changes nothing. Halfway through the delay it reports half of `from` as sent, as a real upload reports progress on its way.
    async fn upload<T>(
        &self,
        from: &Path,
        progress: &Progress,
        op: impl FnOnce(&mut Inner) -> Result<T, VfsError>,
    ) -> Result<T, VfsError> {
        let delay = {
            let mut inner = self.inner.lock().unwrap();
            inner.in_flight += 1;
            inner.calls += 1;
            inner.uploads += 1;
            inner.peak = inner.peak.max(inner.in_flight);
            inner.upload_delay
        };
        let _in_flight = InFlight(&self.inner);
        tokio::time::sleep(delay / 2).await;
        progress(std::fs::metadata(from).map_or(0, |metadata| metadata.len()) / 2);
        tokio::time::sleep(delay - delay / 2).await;
        let (lose, result) = {
            let mut inner = self.inner.lock().unwrap();
            let result = match inner.error.clone() {
                Some(error) => Err(error),
                None => op(&mut inner),
            };
            (inner.lose_answers, result)
        };
        if lose && result.is_ok() {
            return std::future::pending().await;
        }
        result
    }
}

/// Whether a remote whose ids are paths can hold `name`: a name with `/`, and `.` and `..`, would make a path that names another item.
fn fits_a_path(name: &str) -> bool {
    !name.contains('/') && name != "." && name != ".."
}

/// An item's path: `/{name}` in the top folder, and `{folder}/{name}` below it.
fn path_of(folder: &ItemId, name: &str) -> ItemId {
    if folder.0 == "/" {
        ItemId(format!("/{name}"))
    } else {
        ItemId(format!("{}/{name}", folder.0))
    }
}

/// Gives every stored id and parent at or under `from` the same place under `to`. Written apart from the core's own rule, so a test catches a mistake in it.
fn rekey(stored: &mut [Stored], from: &ItemId, to: &ItemId) {
    let inside = format!("{}/", from.0);
    let moved = |id: &ItemId| match id.0.strip_prefix(&inside) {
        Some(rest) => ItemId(format!("{}/{rest}", to.0)),
        None if id == from => to.clone(),
        None => id.clone(),
    };
    for stored in stored {
        stored.item.id = moved(&stored.item.id);
        stored.parent = stored.parent.as_ref().map(moved);
    }
}

/// Stores a new item and returns it. Its id and its modified time come from `added`, unless ids are paths: then the id is the item's path.
fn allocate(
    inner: &mut Inner,
    parent: Option<ItemId>,
    name: &str,
    kind: Kind,
    contents: &[u8],
    paths: bool,
) -> Item {
    inner.added += 1;
    let number = inner.added;
    let id = if paths {
        path_of(parent.as_ref().expect("a path id needs a folder"), name)
    } else {
        ItemId(format!("item-{number}"))
    };
    let item = Item {
        id,
        name: name.to_string(),
        attributes: Attributes {
            kind,
            size: contents.len() as u64,
            modified: UNIX_EPOCH + Duration::from_secs(number),
            revision: (kind == Kind::File).then(|| next_revision(inner)),
            read_only: false,
        },
    };
    inner.stored.push(Stored {
        item: item.clone(),
        parent,
        contents: contents.to_vec(),
        link: Vec::new(),
        thumbnail: None,
        takes_nothing_new: false,
    });
    item
}

impl Default for MemoryProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn find<'a>(stored: &'a [Stored], id: &ItemId) -> Result<&'a Stored, VfsError> {
    stored
        .iter()
        .find(|stored| stored.item.id == *id)
        .ok_or(VfsError::NotFound)
}

#[async_trait::async_trait]
impl Provider for MemoryProvider {
    fn root(&self) -> ItemId {
        ItemId(if self.paths { "/" } else { "root" }.to_string())
    }

    fn ids_are_paths(&self) -> bool {
        self.paths
    }

    fn check_new_item(&self, folder: &ItemId, name: &str) -> Result<(), VfsError> {
        self.check_new(&self.inner.lock().unwrap(), folder, name)
    }

    fn asks_may_add(&self) -> bool {
        self.inner.lock().unwrap().answer_may_add
    }

    async fn ask_may_add(&self, folder: &ItemId) -> Result<(), VfsError> {
        self.inner.lock().unwrap().may_add_asks += 1;
        self.answer(|inner| {
            let stored = find(&inner.stored, folder)?;
            if stored.item.attributes.read_only {
                Err(VfsError::AccessDenied)
            } else {
                Ok(())
            }
        })
        .await
    }

    async fn item(&self, id: &ItemId) -> Result<Item, VfsError> {
        self.answer(|inner| Ok(shown(inner, &find(&inner.stored, id)?.item)))
            .await
    }

    async fn list(&self, folder: &ItemId) -> Result<Vec<Item>, VfsError> {
        self.answer(|inner| {
            if find(&inner.stored, folder)?.item.attributes.kind != Kind::Folder {
                return Err(VfsError::NotAFolder);
            }
            Ok(inner
                .stored
                .iter()
                .filter(|stored| stored.parent.as_ref() == Some(folder))
                .map(|stored| shown(inner, &stored.item))
                .collect())
        })
        .await
    }

    async fn read_link(&self, id: &ItemId) -> Result<Vec<String>, VfsError> {
        self.answer(|inner| {
            let stored = find(&inner.stored, id)?;
            if stored.item.attributes.kind != Kind::Link {
                return Err(VfsError::NotSupported);
            }
            Ok(stored.link.clone())
        })
        .await
    }

    async fn read(&self, id: &ItemId, offset: u64, length: u32) -> Result<Vec<u8>, VfsError> {
        self.answer(|inner| {
            inner.largest_read = inner.largest_read.max(length);
            let file = find(&inner.stored, id)?;
            match file.item.attributes.kind {
                Kind::File => {}
                Kind::Link => return Err(VfsError::NotSupported),
                Kind::Folder => return Err(VfsError::IsAFolder),
            }
            let size = file.contents.len() as u64;
            let start = offset.min(size) as usize;
            let end = (offset.saturating_add(u64::from(length))).min(size) as usize;
            Ok(file.contents[start..end].to_vec())
        })
        .await
    }

    async fn space(&self) -> Result<Space, VfsError> {
        self.answer(|_| {
            Ok(Space {
                total: 1_000_000,
                free: 250_000,
            })
        })
        .await
    }

    async fn locate(&self, reference: &str) -> Result<Option<Vec<ItemId>>, VfsError> {
        self.answer(|inner| {
            let mut at = find(&inner.stored, &ItemId(reference.to_string()))?;
            let mut chain = Vec::new();
            while let Some(parent) = &at.parent {
                chain.push(at.item.id.clone());
                // A folder removed behind the mount's back leaves what it held in no folder.
                let Ok(found) = find(&inner.stored, parent) else {
                    return Ok(None);
                };
                at = found;
            }
            chain.reverse();
            Ok(Some(chain))
        })
        .await
    }

    fn reference(&self, id: &ItemId) -> Option<String> {
        (*id != self.root()).then(|| id.0.clone())
    }

    async fn thumbnail(&self, id: &ItemId, size: u32) -> Result<Option<Thumbnail>, VfsError> {
        let _ = size;
        self.answer(|inner| Ok(find(&inner.stored, id)?.thumbnail.clone()))
            .await
    }

    fn can_write(&self) -> bool {
        true
    }

    fn can_copy(&self) -> bool {
        true
    }

    async fn copy_file(&self, id: &ItemId, to: &ItemId, name: &str) -> Result<Item, VfsError> {
        self.answer(|inner| {
            if let Some((failed, error)) = &inner.fail_copy {
                if failed == id {
                    return Err(error.clone());
                }
            }
            let contents = {
                let source = find(&inner.stored, id)?;
                match source.item.attributes.kind {
                    Kind::File => {}
                    Kind::Link => return Err(VfsError::NotSupported),
                    Kind::Folder => return Err(VfsError::IsAFolder),
                }
                source.contents.clone()
            };
            self.takes_new_item(inner, to, name)?;
            Ok(allocate(
                inner,
                Some(to.clone()),
                name,
                Kind::File,
                &contents,
                self.paths,
            ))
        })
        .await
    }

    async fn create_folder(&self, parent: &ItemId, name: &str) -> Result<Item, VfsError> {
        self.answer(|inner| {
            self.takes_new_item(inner, parent, name)?;
            let parent = Some(parent.clone());
            Ok(allocate(inner, parent, name, Kind::Folder, &[], self.paths))
        })
        .await
    }

    async fn remove(&self, id: &ItemId, parent: &ItemId) -> Result<(), VfsError> {
        self.answer(|inner| {
            inner.removes += 1;
            if let Some(error) = inner.fail_remove.clone() {
                return Err(error);
            }
            if find(&inner.stored, id)?.parent.as_ref() != Some(parent) {
                return Err(VfsError::NotFound);
            }
            let holds_any = |stored: &Stored| stored.parent.as_ref() == Some(id);
            if inner.stored.iter().any(holds_any) {
                return Err(VfsError::NotEmpty);
            }
            inner.stored.retain(|stored| stored.item.id != *id);
            Ok(())
        })
        .await
    }

    async fn rename(
        &self,
        id: &ItemId,
        from: &ItemId,
        to: &ItemId,
        name: &str,
        replace: Option<&ItemId>,
    ) -> Result<Item, VfsError> {
        self.answer(|inner| {
            if find(&inner.stored, id)?.parent.as_ref() != Some(from) {
                return Err(VfsError::NotFound);
            }
            if find(&inner.stored, to)?.item.attributes.kind != Kind::Folder {
                return Err(VfsError::NotAFolder);
            }
            self.check_new(inner, to, name)?;
            if from != to && find(&inner.stored, to)?.item.attributes.read_only {
                return Err(VfsError::AccessDenied);
            }
            // Walk up from `to`: it must not be `id` or sit inside it.
            let mut above = Some(to.clone());
            while let Some(folder) = above {
                if folder == *id {
                    return Err(VfsError::NotSupported);
                }
                above = find(&inner.stored, &folder)
                    .ok()
                    .and_then(|stored| stored.parent.clone());
            }
            if let Some(replace) = replace {
                if find(&inner.stored, replace)?.parent.as_ref() != Some(to) {
                    return Err(VfsError::NotFound);
                }
                let holds_any = |stored: &Stored| stored.parent.as_ref() == Some(replace);
                if inner.stored.iter().any(holds_any) {
                    return Err(VfsError::NotEmpty);
                }
                inner.stored.retain(|stored| stored.item.id != *replace);
            }
            let new_id = if self.paths {
                path_of(to, name)
            } else if inner.rename_changes_ids {
                inner.added += 1;
                ItemId(format!("item-{}", inner.added))
            } else {
                id.clone()
            };
            // A remote whose ids are paths keeps one name per folder.
            if replace.is_none() && new_id != *id && find(&inner.stored, &new_id).is_ok() {
                return Err(VfsError::Conflict);
            }
            let stored = inner.stored.iter_mut().find(|stored| stored.item.id == *id);
            let stored = stored.expect("the item was found before anything changed");
            stored.parent = Some(to.clone());
            stored.item.name = name.to_string();
            if new_id != *id {
                // What the item holds follows it to its new id.
                rekey(&mut inner.stored, id, &new_id);
            }
            Ok(find(&inner.stored, &new_id)?.item.clone())
        })
        .await
    }

    async fn create_file(
        &self,
        parent: &ItemId,
        name: &str,
        from: &Path,
        modified: SystemTime,
        progress: &Progress,
    ) -> Result<Item, VfsError> {
        self.upload(from, progress, |inner| {
            self.takes_new_item(inner, parent, name)?;
            let bytes = std::fs::read(from).map_err(|error| VfsError::Other(error.to_string()))?;
            allocate(
                inner,
                Some(parent.clone()),
                name,
                Kind::File,
                &bytes,
                self.paths,
            );
            let stored = inner.stored.last_mut().expect("the file was just added");
            stored.item.attributes.modified = modified;
            progress(bytes.len() as u64);
            Ok(stored.item.clone())
        })
        .await
    }

    async fn replace_bytes(
        &self,
        id: &ItemId,
        from: &Path,
        base: &Revision,
        modified: SystemTime,
        progress: &Progress,
    ) -> Result<Item, VfsError> {
        self.upload(from, progress, |inner| {
            let bytes = std::fs::read(from).map_err(|error| VfsError::Other(error.to_string()))?;
            let stored = find(&inner.stored, id)?;
            match stored.item.attributes.kind {
                Kind::File => {}
                Kind::Link => return Err(VfsError::NotSupported),
                Kind::Folder => return Err(VfsError::IsAFolder),
            }
            if stored.item.attributes.read_only {
                return Err(VfsError::AccessDenied);
            }
            if stored.item.attributes.revision.as_ref() != Some(base) {
                return Err(VfsError::Conflict);
            }
            let revision = next_revision(inner);
            let stored = inner
                .stored
                .iter_mut()
                .find(|stored| stored.item.id == *id)
                .expect("the file was found before the revision changed");
            stored.contents = bytes.clone();
            stored.item.attributes.size = bytes.len() as u64;
            stored.item.attributes.modified = modified;
            stored.item.attributes.revision = Some(revision);
            progress(bytes.len() as u64);
            Ok(stored.item.clone())
        })
        .await
    }
}

/// An item as `item` and `list` give it.
fn shown(inner: &Inner, item: &Item) -> Item {
    let mut item = item.clone();
    if inner.hide_revisions {
        item.attributes.revision = None;
    }
    if inner.hide_folder_marks && item.attributes.kind == Kind::Folder {
        item.attributes.read_only = false;
    }
    item
}

/// The next revision a byte change gives a file.
fn next_revision(inner: &mut Inner) -> Revision {
    inner.revisions += 1;
    Revision(format!("rev-{}", inner.revisions))
}
