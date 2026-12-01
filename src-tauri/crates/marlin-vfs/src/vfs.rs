use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::{Notify, Semaphore};
use tokio::time::Instant;

use crate::spool::{self, Spool};
use crate::{
    escape, unescape, unique_names, Attributes, Item, ItemId, Kind, NameRules, Provider, Revision,
    Space, Thumbnail, VfsError,
};

mod record;
mod upload;

use record::save_record;
use upload::Attempt;
pub use upload::{Unsent, UnsentState};

/// A file, a folder, or a link. It lives while the OS holds a lookup on it or a handle is open on it, and while it owns a spool file as an item or a new file. The number is never reused in a mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u64);

/// One open file or one open folder listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HandleId(pub u64);

/// What [`Vfs::identify`] found at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identified {
    /// An item the remote has, with the remote's public ID for it. `None` when it has none: the top of the mount, or a folder that only the mount shows.
    Remote(Option<String>),

    /// A file that is only in the spool. It has not reached the remote yet, so it has no ID there.
    New,
}

/// What [`Vfs::copy`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    /// The remote made the copy. The path the mount shows it at, read as [`Vfs::identify`] reads a path.
    To(String),

    /// The copy may not use the provider's copy (decision 0009, choice 7), and nothing changed. The caller copies through the filesystem instead.
    NotEligible,
}

/// Why [`Vfs::copy`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyFailed {
    /// The error that stopped the copy.
    pub error: VfsError,
    /// The copy could not remove everything it made, so part of it can be left.
    pub left_part: bool,
}

impl From<VfsError> for CopyFailed {
    fn from(error: VfsError) -> Self {
        Self {
            error,
            left_part: false,
        }
    }
}

/// What [`Vfs::thumbnail`] found for the item at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Thumbnailed {
    /// The remote's picture of the file. The remote has the file's current bytes.
    Picture(Thumbnail),

    /// The remote has no picture of the item. A folder never has one.
    NoPicture,

    /// The item may not use a provider call (decision 0009, choice 7): the remote does not have the file's current bytes. The file is only in the spool, its bytes in the spool are not sent yet, or a write is fetching them to change them. A picture the remote made would show old bytes or none.
    NotEligible,
}

/// One name in a folder, as the mount shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub node: NodeId,

    /// The name after escaping and de-duplication.
    pub name: String,

    pub attributes: Attributes,
}

/// How a caller wants to open a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Read the file's bytes.
    Read,

    /// Change the file's bytes. A mount with no spool rejects it.
    Write,
}

/// What a rename does when the new name is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IfExists {
    /// The item that holds the name is removed, as POSIX `rename` does.
    Replace,

    /// The rename fails with [`VfsError::Conflict`] (Linux `RENAME_NOREPLACE`).
    Refuse,
}

/// Limits and cache times for one mount.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// How long one provider call may take, including the wait for a free slot. A name change waits this long for its turn, and a write waits this long for room in the spool.
    pub call_timeout: Duration,

    /// How many provider calls may run at once.
    pub max_calls: usize,

    /// How long a folder listing may be reused.
    pub listing_ttl: Duration,

    /// How many folder listings to keep. 0 turns the cache off.
    pub max_listings: usize,

    /// How long an answer about one item's attributes may be reused. Zero turns it off.
    pub attributes_ttl: Duration,

    /// How long the provider's answer to [`Provider::ask_may_add`] for a folder may be reused. Zero asks at every new file.
    pub may_add_ttl: Duration,

    /// How long the account's total and free space may be reused. Zero turns it off.
    pub space_ttl: Duration,

    /// How long a file waits after its last writer closes, or after its last change, before it uploads. An empty file that is only in the spool also waits until no file in the mount has been open for writing for this long (decision 0012).
    pub settle: Duration,

    /// How many uploads may run at once. An upload's byte calls never take a slot of [`Self::max_calls`] and have no [`Self::call_timeout`]. A conflict copy's `item` call, the remove of a stray item, and the check before an adopted file's first try are ordinary calls.
    pub max_uploads: usize,

    /// An upload whose progress has not moved for this long is stopped and fails with [`VfsError::TimedOut`].
    pub upload_stall: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            call_timeout: Duration::from_secs(30),
            max_calls: 16,
            listing_ttl: Duration::from_secs(5),
            max_listings: 64,
            attributes_ttl: Duration::from_secs(5),
            may_add_ttl: Duration::from_secs(60),
            space_ttl: Duration::from_secs(30),
            settle: Duration::from_secs(2),
            max_uploads: 4,
            upload_stall: Duration::from_secs(60),
        }
    }
}

/// When the core asked the provider for an answer, and when the answer came.
#[derive(Clone, Copy)]
struct Asked {
    /// When the call started. Answers are ordered by it, so a slow call's answer is never taken for a later one.
    at: Instant,

    /// `State::generation` when the call started.
    generation: u64,

    /// When the answer came. It is fresh for its time limit from then, until the mount is refreshed.
    answered: Instant,
}

impl Asked {
    fn is_fresh(self, generation: u64, ttl: Duration) -> bool {
        self.generation == generation && self.answered.elapsed() < ttl
    }
}

/// Where the mount shows an item or a new file: a folder, and a name in it.
#[derive(Clone, PartialEq)]
struct Place {
    folder: ItemId,

    /// `unescape` of the name the mount shows, so a duplicate shown as `a (2).txt` is `a (2).txt` here.
    name: String,

    /// The item's remote name when the mount showed it under `name`: `a.txt` for that duplicate. The item keeps `name` only while its remote name is still this (decision 0017). `None` for a new file, whose `name` is its remote name, and for a place read back from a spool record.
    remote: Option<String>,
}

/// What a node is.
enum Identity {
    /// An item the provider has. `place` is where this mount last showed it: `None` only for the root.
    Item { id: ItemId, place: Option<Place> },

    /// An item this mount removed, or replaced by a rename. Its bytes never go anywhere. With an id, calls on it get what the provider answers for that id. On a provider whose ids are paths the path can name another item now, so the node keeps no id, and a call that would ask the provider is [`VfsError::StaleHandle`].
    Removed(Option<ItemId>),

    /// A file that is only in the spool.
    New(Place),

    /// A new file that was removed, or replaced by a rename. It has no name. Its open handles still work.
    Unnamed,
}

impl Identity {
    /// The id the provider knows this node by. A file that is only in the spool has none, and so does an item this mount removed on a provider whose ids are paths.
    fn remote_id(&self) -> Option<&ItemId> {
        match self {
            Identity::Item { id, .. } | Identity::Removed(Some(id)) => Some(id),
            Identity::Removed(None) | Identity::New(_) | Identity::Unnamed => None,
        }
    }
}

/// Where a file's bytes are. Decision 0005 calls `Clean` "Clean"; every other state in its table is `Spooled`.
#[derive(Clone)]
enum Bytes {
    /// The remote has them. Reads ask the provider.
    Clean,

    /// A first write or a truncate is making the spool file. Reads still ask the provider. The fetch holds the lock; another write or truncate waits on it, then looks again.
    Fetching(Arc<tokio::sync::Mutex<()>>),

    /// The spool file is the file: every read, the size, and the modified time come from it.
    Spooled(SpoolId),
}

/// One spool file, by the number that names it in the spool folder.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct SpoolId(u64);

/// One file in the spool folder.
struct SpoolFile {
    path: PathBuf,

    /// The file's length on the disk, which the mount shows.
    size: u64,

    /// Room that the edit in flight counted beyond `size`. [`State::spool_used`] counts both.
    reserved: u64,

    modified: SystemTime,

    /// Held by each write and truncate from its room check to the end of its disk call, so two edits never interleave their size and room accounting, whichever handle they come through.
    edits: Arc<tokio::sync::Mutex<()>>,

    /// The node whose bytes this file holds.
    node: NodeId,

    /// The revision of the remote bytes this file was based on. `None` for a new file, and for an item whose provider gave no revision.
    base: Option<Revision>,

    /// Goes up on every change to the bytes or the modified time. A confirmed upload deletes the file only when this is the value the try started with.
    version: u64,

    /// True from an edit's room reservation until its disk call has been accounted. Edits of one file already run one at a time.
    editing: bool,

    /// When the next try may start.
    due: Instant,

    /// The try that is running, if one is.
    attempt: Option<Attempt>,

    /// Why the last try did not land, until a try lands, an edit clears it, or `upload::try_again` clears a refusal.
    failure: Option<upload::Failure>,

    /// Whether a byte call of this file may have reached the remote.
    sent: Sent,

    /// The record last written for this file. `None` until a write succeeds.
    written: Option<record::Record>,
}

/// Whether a byte call of a spool file may have reached the remote. A failed or stopped try may still have landed, so only a confirm that applies an answer goes back to `Never`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sent {
    /// No try has started since the last answer was applied.
    Never,

    /// A try started in this run.
    ThisRun,

    /// A try started in an earlier run, and the remote has not been checked for it. The next try checks first (decision 0005, choice 10).
    EarlierRun,
}

struct Node {
    identity: Identity,
    lookups: u64,
    handles: u64,

    /// Handles open on this node with [`Access::Write`].
    writers: u64,

    /// What the provider last said about the item.
    attributes: Option<(Asked, Attributes)>,

    /// The provider's last yes (`true`) or no (`false`) to [`Provider::ask_may_add`] for this folder.
    may_add: Option<(Asked, bool)>,

    bytes: Bytes,
}

enum Opened {
    File { node: NodeId, access: Access },
    Folder { node: NodeId, entries: Vec<Entry> },
}

/// What holds one name in a folder, as the mount shows it.
enum Holder {
    /// An item in the provider's listing, with its remote name, and its shown name.
    Item { item: Item, name: String },

    /// A file that is only in the spool, and its shown name (`escape` of its remote name).
    New { node: NodeId, name: String },
}

impl Holder {
    fn name(&self) -> &str {
        match self {
            Holder::Item { name, .. } | Holder::New { name, .. } => name,
        }
    }

    fn kind(&self) -> Kind {
        match self {
            Holder::Item { item, .. } => item.attributes.kind,
            Holder::New { .. } => Kind::File,
        }
    }
}

/// One folder's listing, as the provider last gave it and as the mount shows it.
#[derive(Clone)]
struct Listing {
    asked: Asked,

    /// The items with the names the remote uses. This mount's own changes edit this list.
    remote: Arc<Vec<Item>>,

    /// The ending the provider adds to the name of each item in `remote` that has one ([`Provider::name_ending`]), by id. A suffix goes before it.
    endings: Arc<HashMap<ItemId, String>>,

    /// `remote` after `unique_names`: what a lookup and an open folder read, before new files are laid over it.
    shown: Arc<Vec<Item>>,

    /// Where each name in `shown` is, by its key, so a lookup does not walk the folder.
    index: Arc<HashMap<String, usize>>,
}

impl Listing {
    /// A listing of `remote`, with the names the mount shows and the index that finds them. `last_shown` is [`last_shown`] of the folder.
    fn new(
        asked: Asked,
        remote: Arc<Vec<Item>>,
        rules: &NameRules,
        provider: &dyn Provider,
        last_shown: &HashMap<ItemId, String>,
    ) -> Self {
        let endings = remote
            .iter()
            .filter_map(|item| {
                provider
                    .name_ending(item)
                    .map(|ending| (item.id.clone(), ending.to_string()))
            })
            .collect();
        let mut shown = remote.to_vec();
        unique_names(&mut shown, rules, &[], &endings, last_shown);
        let index = shown
            .iter()
            .enumerate()
            .map(|(at, item)| ((rules.key)(&item.name), at))
            .collect();
        Self {
            asked,
            remote,
            endings: Arc::new(endings),
            shown: Arc::new(shown),
            index: Arc::new(index),
        }
    }
}

struct State {
    nodes: HashMap<NodeId, Node>,
    /// Ordered, so the ids at and under a path are one range ([`held_under`]).
    by_item: BTreeMap<ItemId, NodeId>,
    next_node: u64,
    handles: HashMap<HandleId, Opened>,
    next_handle: u64,
    listings: HashMap<ItemId, Listing>,
    space: Option<(Asked, Space)>,
    generation: u64,

    /// When this mount last changed what a folder holds, or tried to. A listing the core asked for at or before that time, and that answers after it, is not kept. Entries older than the call time limit are dropped: no listing still in flight can be older.
    changed: HashMap<ItemId, Instant>,

    /// When this mount last dropped the listings at and under a path, on a provider whose ids are paths ([`forget_paths`]). A listing the core asked for at or before that time, and that answers after it, is not kept: its folder's path may name another folder now, or none.
    paths_changed: Option<Instant>,

    spools: HashMap<SpoolId, SpoolFile>,

    /// For each folder, its new files by the key of the name they show under. A folder with none has no entry.
    new_files: HashMap<ItemId, HashMap<String, NodeId>>,

    /// The sum of `size` and `reserved` over every [`SpoolFile`].
    spool_used: u64,

    /// When a spool file may next be sent. An entry stays after the file changes. The uploader drops one that cannot start, or moves it to `held`.
    queue: BTreeSet<(Instant, SpoolId)>,

    /// Empty new files the uploader took from the queue while the mount was not quiet. The uploader puts them back in the queue once nothing in the mount has been open for writing for the settle time (decision 0012). A file is in `queue` or here, never both: `schedule` and `discard` take it out of here.
    held: BTreeSet<SpoolId>,

    /// When the mount's last handle open for writing closed. `None` until one has.
    writers_closed: Option<Instant>,
}

/// How much of a remote file one fetch reads at a time. A stored size never limits a read, so the piece size is the only cap.
const PIECE: u32 = 4 * 1024 * 1024;

/// The mount core. With a spool it can create, write, cut, rename, and remove a file locally, and [`Vfs::run_uploads`] sends those files. Adapters share one value across tasks. The state lock is never held across a provider call. Three spool file calls run under it: deleting a spool file, and reading its length and modified time for its record and writing the record. `take_writes` also reads the spool folder under it, before any other call can run. A separate lock, `changes`, is held across the provider call of a name change and of each item a copy makes, and across the confirm of an upload.
pub struct Vfs {
    provider: Arc<dyn Provider>,

    /// The provider's ids are paths ([`Provider::ids_are_paths`]). Read once, when the mount starts.
    paths: bool,

    rules: NameRules,
    options: Options,
    permits: Semaphore,

    /// One change runs at a time in this mount. A rename names two folders, and one lock for all changes needs no lock order.
    changes: tokio::sync::Mutex<()>,

    /// Shared with a disk call, which accounts for the edit before it lets the next one in.
    state: Arc<Mutex<State>>,

    /// Wakes a write that is waiting for the spool to shrink.
    room: Arc<Notify>,

    /// Wakes the uploader. Shared so a disk call can wake it after it drops the state lock. `notify_one` keeps a wake that arrives while the uploader is busy.
    uploads: Arc<Notify>,

    spool: Option<Spool>,

    /// Spool files from an earlier run that [`Self::take_writes`] could not place.
    unplaced: Vec<PathBuf>,

    /// Paths for the background thread that syncs a spool file after its last close. `None` without a spool. Dropping it ends the thread; it is never joined.
    syncs: Option<std::sync::mpsc::Sender<PathBuf>>,

    /// The next spool file's number, which is also its name in the spool folder. A file already there keeps its number.
    next_spool: std::sync::atomic::AtomicU64,

    watcher: Option<Box<CallWatcher>>,
}

/// Hears how one provider call ended: `None` for a value, or the error.
type CallWatcher = dyn Fn(Option<&VfsError>) + Send + Sync;

impl Vfs {
    /// The node id of the folder at the top of the mount.
    pub const ROOT: NodeId = NodeId(1);

    /// Starts a mount on `provider` using these name rules and limits. It takes no writes until [`Self::take_writes`].
    pub fn new(provider: Arc<dyn Provider>, rules: NameRules, options: Options) -> Self {
        let root = provider.root();
        let paths = provider.ids_are_paths();
        let mut nodes = HashMap::new();
        let mut by_item = BTreeMap::new();
        nodes.insert(
            Self::ROOT,
            Node {
                identity: Identity::Item {
                    id: root.clone(),
                    place: None,
                },
                lookups: 0,
                handles: 0,
                writers: 0,
                attributes: None,
                may_add: None,
                bytes: Bytes::Clean,
            },
        );
        by_item.insert(root, Self::ROOT);
        Self {
            provider,
            paths,
            rules,
            permits: Semaphore::new(options.max_calls),
            options,
            changes: tokio::sync::Mutex::new(()),
            state: Arc::new(Mutex::new(State {
                nodes,
                by_item,
                next_node: 2,
                handles: HashMap::new(),
                next_handle: 1,
                listings: HashMap::new(),
                space: None,
                generation: 0,
                changed: HashMap::new(),
                paths_changed: None,
                spools: HashMap::new(),
                new_files: HashMap::new(),
                spool_used: 0,
                queue: BTreeSet::new(),
                held: BTreeSet::new(),
                writers_closed: None,
            })),
            room: Arc::new(Notify::new()),
            uploads: Arc::new(Notify::new()),
            spool: None,
            unplaced: Vec::new(),
            syncs: None,
            next_spool: std::sync::atomic::AtomicU64::new(1),
            watcher: None,
        }
    }

    /// Tells `watcher` how every provider call ended: `None` for a value, or the error. The core's own time limit reports [`VfsError::TimedOut`]. A call the adapter cancels reports nothing, and neither does a listing, an attributes answer, or a space answer the core already holds. An upload's byte call reports like any other call, and an upload the core stops reports nothing.
    pub fn watch_calls(
        mut self,
        watcher: impl Fn(Option<&VfsError>) + Send + Sync + 'static,
    ) -> Self {
        self.watcher = Some(Box::new(watcher));
        self
    }

    /// The mount's spool. A mount with none takes no writes: [`VfsError::ReadOnly`].
    fn spool(&self) -> Result<&Spool, VfsError> {
        self.spool.as_ref().ok_or(VfsError::ReadOnly)
    }

    /// Lets the mount take writes into `spool`, and puts back to work what an earlier run left in that folder.
    ///
    /// A file whose writers had closed is queued again. A file that was still open is queued as a recovered copy. A file the record cannot place is listed by [`Self::unplaced_spool_files`]. Without a spool, opening a file for writing, [`Self::create`], [`Self::truncate`], and [`Self::set_modified`] are [`VfsError::ReadOnly`].
    pub fn take_writes(mut self, spool: Spool) -> Result<Self, VfsError> {
        let (unplaced, next) = {
            let mut state = self.state.lock().unwrap();
            record::recover(&mut state, &spool.folder, spool.stays_local, &self.rules)
                .map_err(spool::map_io)?
        };
        self.unplaced = unplaced;
        self.next_spool
            .store(next, std::sync::atomic::Ordering::Relaxed);
        self.spool = Some(spool);
        let (sender, receiver) = std::sync::mpsc::channel::<PathBuf>();
        std::thread::Builder::new()
            .name("marlin-vfs-sync".into())
            .spawn(move || {
                for path in receiver {
                    let _ = spool::sync_to_disk(&path);
                }
            })
            .map_err(spool::map_io)?;
        self.syncs = Some(sender);
        Ok(self)
    }

    /// Spool files from an earlier run that this mount could not place. The mount helper reports them (#602).
    pub fn unplaced_spool_files(&self) -> &[PathBuf] {
        &self.unplaced
    }

    /// Whether this core can serve a read-write mount: the provider can write, and [`Self::take_writes`] gave the mount a spool. Each adapter asks once, before it mounts, and mounts read-only when this is `false`. The core does not check it on each call: a provider without the write calls answers [`VfsError::ReadOnly`] for them.
    pub fn writable(&self) -> bool {
        self.spool.is_some() && self.provider.can_write()
    }

    /// Finds `name` in `parent` and adds one lookup to the item's node.
    pub async fn lookup(&self, parent: NodeId, name: &str) -> Result<Entry, VfsError> {
        loop {
            let parent_item = self.folder_of(parent)?;
            let listing = self.listing(&parent_item).await;
            let mut state = self.state.lock().unwrap();
            // A rename on a provider whose ids are paths can move the folder while its listing is asked for. The answer, or the error, is about the old path.
            if folder_id(&state, parent)? != parent_item {
                continue;
            }
            let listing = listing?;
            // The holder and the lookup share this lock, so a remove cannot drop a new file between them.
            let Some(holder) = resolve(&state, &self.rules, &parent_item, &listing, name) else {
                return Err(VfsError::NotFound);
            };
            let entry = entry_for(&mut state, &self.rules, &parent_item, &listing, holder);
            state.nodes.get_mut(&entry.node).unwrap().lookups += 1;
            return Ok(entry);
        }
    }

    /// Gives `lookups` lookups back. The node goes away when nothing holds it: no lookup, no open handle, and no spool file it owns as an item or a new file.
    pub fn forget(&self, node: NodeId, lookups: u64) {
        let mut state = self.state.lock().unwrap();
        let Some(found) = state.nodes.get_mut(&node) else {
            return;
        };
        found.lookups = found.lookups.saturating_sub(lookups);
        drop_unreferenced(&mut state, &self.room, node);
    }

    /// This node's attributes. A spooled file answers from the spool. Anything else is the answer the node holds while it is fresh, or a new one from the provider.
    pub async fn attributes(&self, node: NodeId) -> Result<Attributes, VfsError> {
        loop {
            let (item, at, generation) = {
                let state = self.state.lock().unwrap();
                let Some(found) = state.nodes.get(&node) else {
                    return Err(VfsError::StaleHandle);
                };
                if let Some(attributes) = spool_attributes(&state, node) {
                    return Ok(attributes);
                }
                if let Some((held, attributes)) = found.attributes.clone() {
                    if held.is_fresh(state.generation, self.options.attributes_ttl) {
                        return Ok(attributes);
                    }
                }
                let Some(item) = found.identity.remote_id() else {
                    return Err(VfsError::StaleHandle);
                };
                (item.clone(), Instant::now(), state.generation)
            };
            let answer = self.call(self.provider.item(&item)).await;
            let asked = Asked {
                at,
                generation,
                answered: Instant::now(),
            };
            let mut state = self.state.lock().unwrap();
            if let Some(spooled) = spool_attributes(&state, node) {
                return Ok(spooled);
            }
            if !state.nodes.contains_key(&node) {
                return answer.map(|answer| answer.attributes);
            }
            // The node's path moved while this call waited, so the answer, or the error, is about the old path.
            if !holds_id(&state, node, &item) {
                continue;
            }
            let found = state.nodes.get_mut(&node).unwrap();
            return Ok(remember(&mut found.attributes, asked, answer?.attributes));
        }
    }

    /// The target of the link `node`, as the OS gets it: a path from the link's folder that stays inside the mount (decision 0018). A link whose target is missing still has one. The provider names the place from the top of the mount down, and this turns those names into `..` for each folder above the part they share, then the rest of the target, with each name escaped as the mount shows it. No parts gives `.`. The path never starts with `/` and never climbs above the top of the mount, and this is the one place that keeps that rule. Each call asks the provider: the core keeps no target. A node that is not a link is [`VfsError::NotSupported`]. A node that is gone, or that is no longer an item in a folder, is [`VfsError::StaleHandle`]. A folder on the way that the core holds no node for is [`VfsError::NotFound`].
    pub async fn read_link(&self, node: NodeId) -> Result<String, VfsError> {
        loop {
            let id = {
                let state = self.state.lock().unwrap();
                let Some(found) = state.nodes.get(&node) else {
                    return Err(VfsError::StaleHandle);
                };
                if held_kind(node, found) != Some(Kind::Link) {
                    return Err(VfsError::NotSupported);
                }
                let Identity::Item { id, .. } = &found.identity else {
                    return Err(VfsError::StaleHandle);
                };
                id.clone()
            };
            let target = self.call(self.provider.read_link(&id)).await;
            let state = self.state.lock().unwrap();
            // The node's path moved while this call waited, so the answer, or the error, is about the old path.
            if !holds_id(&state, node, &id) {
                continue;
            }
            let target = target?;
            // The answer names a place from the top of the mount, so only the folder the link is in now decides the path to it.
            let Identity::Item {
                place: Some(place), ..
            } = &state.nodes[&node].identity
            else {
                return Err(VfsError::StaleHandle);
            };
            let Some(above) = places_above(&state, &place.folder) else {
                return Err(VfsError::NotFound);
            };
            // The provider names the target by remote names, so the folders compare by theirs.
            let folder: Vec<&str> = above
                .iter()
                .map(|above| above.remote.as_deref().unwrap_or(&above.name))
                .collect();
            // An empty name names nothing, and kept it would make the path start with `/`.
            let target: Vec<&str> = target
                .iter()
                .map(String::as_str)
                .filter(|name| !name.is_empty())
                .collect();
            let shared = folder
                .iter()
                .zip(&target)
                .take_while(|(name, wanted)| name == wanted)
                .count();
            let mut parts = Vec::new();
            for _ in shared..folder.len() {
                parts.push("..".to_string());
            }
            for name in &target[shared..] {
                parts.push(escape(name, &self.rules));
            }
            if parts.is_empty() {
                return Ok(".".to_string());
            }
            return Ok(parts.join("/"));
        }
    }

    /// Opens a folder. The handle holds no listing until [`Self::rewind_folder`] takes one: an adapter calls it for every read from offset 0. The folder keeps a handle reference until `release`. A file or a link is [`VfsError::NotAFolder`].
    pub fn open_folder(&self, node: NodeId) -> Result<HandleId, VfsError> {
        let mut state = self.state.lock().unwrap();
        let Some(opened) = state.nodes.get_mut(&node) else {
            return Err(VfsError::StaleHandle);
        };
        if matches!(held_kind(node, opened), Some(Kind::File | Kind::Link)) {
            return Err(VfsError::NotAFolder);
        }
        opened.handles += 1;
        Ok(insert_handle(
            &mut state,
            Opened::Folder {
                node,
                entries: Vec::new(),
            },
        ))
    }

    /// Takes the folder's listing into an open folder handle and freezes it there, as a read from offset 0 asks: the first read and every rewind. Each item in the new listing gains a handle reference, and each item in the one it replaces loses one. New files are part of the frozen copy. An unknown handle, or one that is not a folder, is [`VfsError::StaleHandle`].
    pub async fn rewind_folder(&self, handle: HandleId) -> Result<(), VfsError> {
        loop {
            let node = match self.state.lock().unwrap().handles.get(&handle) {
                Some(Opened::Folder { node, .. }) => *node,
                _ => return Err(VfsError::StaleHandle),
            };
            let item = self.folder_of(node)?;
            let listing = self.listing(&item).await;
            let mut state = self.state.lock().unwrap();
            // The handle can be released while the listing is fetched.
            if !matches!(state.handles.get(&handle), Some(Opened::Folder { .. })) {
                return Err(VfsError::StaleHandle);
            }
            // A rename on a provider whose ids are paths can move the folder while its listing is asked for. The answer, or the error, is about the old path.
            if folder_id(&state, node)? != item {
                continue;
            }
            let listing = listing?;
            let entries = folder_entries(&mut state, &self.rules, &item, &listing);
            let Some(Opened::Folder { entries: held, .. }) = state.handles.get_mut(&handle) else {
                unreachable!("the handle was checked under this lock");
            };
            // The new references come first, so an item in both listings keeps its node.
            let old = std::mem::replace(held, entries);
            drop_handle_refs(
                &mut state,
                &self.room,
                old.into_iter().map(|entry| entry.node),
            );
            return Ok(());
        }
    }

    /// Returns one stored page of a folder handle. Past the end is empty, and these entries are not lookups.
    pub fn read_folder(
        &self,
        handle: HandleId,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<Entry>, VfsError> {
        let state = self.state.lock().unwrap();
        let Some(Opened::Folder { entries, .. }) = state.handles.get(&handle) else {
            return Err(VfsError::StaleHandle);
        };
        let start = offset.min(entries.len());
        let end = start.saturating_add(limit).min(entries.len());
        Ok(entries[start..end].to_vec())
    }

    /// Opens a file for `access`. A folder is [`VfsError::IsAFolder`]. A link opens for reading only, and a read through it is [`VfsError::NotSupported`]: macOS opens a link itself (`O_SYMLINK`) when a copy reads the link's extended attributes, and Finder's copy of a link fails without that open (decision 0018). A write on a mount with no spool is [`VfsError::ReadOnly`]. A file the provider marks read-only is [`VfsError::AccessDenied`], and nothing is spooled. Opening for write asks the provider nothing: it decides the kind from what the node holds.
    pub async fn open(&self, node: NodeId, access: Access) -> Result<HandleId, VfsError> {
        if access == Access::Write {
            self.check_writable(node)?;
        } else {
            let attributes = self.attributes(node).await?;
            if attributes.kind == Kind::Folder {
                return Err(VfsError::IsAFolder);
            }
        }
        let mut state = self.state.lock().unwrap();
        let Some(opened) = state.nodes.get_mut(&node) else {
            return Err(VfsError::StaleHandle);
        };
        opened.handles += 1;
        if access == Access::Write {
            opened.writers += 1;
            if let Bytes::Spooled(id) = opened.bytes {
                let _ = save_record(&mut state, id);
            }
        }
        Ok(insert_handle(&mut state, Opened::File { node, access }))
    }

    /// Reads one byte range. A spooled file is read from the spool, for every handle on it. The size a node holds never limits a read, so a file that grows can be read to its new end. A link has no bytes: [`VfsError::NotSupported`].
    pub async fn read(
        &self,
        handle: HandleId,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, VfsError> {
        loop {
            let source = {
                let state = self.state.lock().unwrap();
                let Some(Opened::File { node, .. }) = state.handles.get(&handle) else {
                    return Err(VfsError::StaleHandle);
                };
                let Some(found) = state.nodes.get(node) else {
                    return Err(VfsError::StaleHandle);
                };
                // A link has no bytes of its own. A read of the remote's would read what it points to.
                if held_kind(*node, found) == Some(Kind::Link) {
                    return Err(VfsError::NotSupported);
                }
                match &found.bytes {
                    Bytes::Spooled(id) => ReadSource::Spool {
                        id: *id,
                        path: state.spools[id].path.clone(),
                    },
                    Bytes::Clean | Bytes::Fetching(_) => match found.identity.remote_id() {
                        Some(id) => ReadSource::Remote(id.clone()),
                        None => return Err(VfsError::StaleHandle),
                    },
                }
            };
            match source {
                ReadSource::Spool { id, path } => {
                    let read =
                        tokio::task::spawn_blocking(move || spool::read_at(&path, offset, length))
                            .await;
                    match read {
                        Ok(Ok(bytes)) => return Ok(bytes),
                        // A confirmed upload deleted the spool file after this read took its path, so the next pass reads from where the node's bytes are now.
                        Ok(Err(error))
                            if error.kind() == std::io::ErrorKind::NotFound
                                && !upload::node_holds(&self.state.lock().unwrap(), id) => {}
                        Ok(Err(error)) => return Err(spool::map_io(error)),
                        Err(error) => return Err(VfsError::Other(error.to_string())),
                    }
                }
                ReadSource::Remote(id) => {
                    let read = self.call(self.provider.read(&id, offset, length)).await;
                    let state = self.state.lock().unwrap();
                    // The node's path moved while this read waited, so the answer, or the error, is about the old path. The next pass reads where the node's bytes are now.
                    let moved = match state.handles.get(&handle) {
                        Some(Opened::File { node, .. }) => !holds_id(&state, *node, &id),
                        _ => false,
                    };
                    if !moved {
                        return read;
                    }
                }
            }
        }
    }

    /// Writes `data` at `offset`. A handle that is not open for write is [`VfsError::AccessDenied`]: a mount with no spool has none. So is the first write to a clean file when the answer it fetches, or holds fresh, marks the file read-only, and nothing is spooled. An empty write changes nothing. An adapter that already owns the bytes passes a `Vec`, which is not copied again.
    pub async fn write(
        &self,
        handle: HandleId,
        offset: u64,
        data: impl Into<Vec<u8>>,
    ) -> Result<(), VfsError> {
        let node = {
            let state = self.state.lock().unwrap();
            match state.handles.get(&handle) {
                Some(Opened::File { node, access }) => {
                    if *access != Access::Write {
                        return Err(VfsError::AccessDenied);
                    }
                    *node
                }
                _ => return Err(VfsError::StaleHandle),
            }
        };
        let data: Vec<u8> = data.into();
        if data.is_empty() {
            return Ok(());
        }
        let data = Arc::new(data);
        self.edit(node, Edit::Write { offset, data }).await
    }

    /// Cuts or grows a file. A mount with no spool answers [`VfsError::ReadOnly`], a folder is [`VfsError::IsAFolder`], a link is [`VfsError::NotSupported`], and a file the provider marks read-only is [`VfsError::AccessDenied`]. Nothing is spooled for that file. Cutting a clean file to zero reads nothing from the provider.
    pub async fn truncate(&self, node: NodeId, size: u64) -> Result<Attributes, VfsError> {
        self.check_writable(node)?;
        self.edit(node, Edit::SetLen(size)).await?;
        let state = self.state.lock().unwrap();
        spool_attributes(&state, node).ok_or(VfsError::StaleHandle)
    }

    /// Sets the modified time of a spooled file. The upload sends that time with the file's bytes.
    ///
    /// A clean or fetching file, a folder, and a link are left as they are: no provider call sets only a time, and fetching a whole file to send a time is not worth it. A mount with no spool is [`VfsError::ReadOnly`]. A node that is gone is [`VfsError::StaleHandle`].
    pub async fn set_modified(
        &self,
        node: NodeId,
        modified: SystemTime,
    ) -> Result<Attributes, VfsError> {
        self.spool()?;
        // The lock's scope ends before the await, so an adapter can spawn this call.
        let spooled = {
            let mut state = self.state.lock().unwrap();
            let Some(found) = state.nodes.get(&node) else {
                return Err(VfsError::StaleHandle);
            };
            match found.bytes {
                Bytes::Spooled(id) => {
                    state.spools.get_mut(&id).unwrap().modified = modified;
                    upload::bytes_changed(&mut state, id);
                    upload::schedule(
                        &mut state,
                        &self.uploads,
                        id,
                        Instant::now() + self.options.settle,
                    );
                    let _ = save_record(&mut state, id);
                    spool_attributes(&state, node)
                }
                _ => None,
            }
        };
        match spooled {
            Some(attributes) => Ok(attributes),
            None => self.attributes(node).await,
        }
    }

    /// Puts a spooled file's bytes and its record on the disk (decision 0005, choice 5).
    ///
    /// `close` returns when the bytes are in the spool. This returns when they are on the disk. Neither waits for the upload. A clean or fetching file, and a mount with no spool, has nothing local to put there. A node that is gone is [`VfsError::StaleHandle`].
    pub async fn fsync(&self, node: NodeId) -> Result<(), VfsError> {
        let path = {
            let mut state = self.state.lock().unwrap();
            let Some(found) = state.nodes.get(&node) else {
                return Err(VfsError::StaleHandle);
            };
            let Bytes::Spooled(id) = found.bytes else {
                return Ok(());
            };
            save_record(&mut state, id).map_err(spool::map_io)?;
            state.spools[&id].path.clone()
        };
        tokio::task::spawn_blocking(move || spool::sync_to_disk(&path))
            .await
            .map_err(|error| VfsError::Other(error.to_string()))?
            .map_err(spool::map_io)
    }

    /// Makes a new empty file named `name` in `parent`, opens it, and counts one lookup and one handle. `name` is the name the OS sent. A mount with no spool answers [`VfsError::ReadOnly`], and a name that is taken is [`VfsError::Conflict`]. A name the remote cannot hold in `parent` is the error [`Provider::check_new_item`] gives, and a `parent` the provider marks read-only, or the provider's answer to [`Provider::ask_may_add`] is no, is [`VfsError::AccessDenied`]. Nothing is made in either case, unless the name stays on this computer.
    pub async fn create(
        &self,
        parent: NodeId,
        name: &str,
        access: Access,
    ) -> Result<(Entry, HandleId), VfsError> {
        self.spool()?;
        let _changes = self.lock_changes().await?;
        let parent_item = self.folder_of(parent)?;
        let (_, existing) = self.find(&parent_item, name).await?;
        if existing.is_some() {
            return Err(VfsError::Conflict);
        }
        self.check_new_file(parent, &parent_item, name).await?;
        // The spool file names its node, so the number comes first.
        let node = {
            let mut state = self.state.lock().unwrap();
            state.next_node += 1;
            NodeId(state.next_node - 1)
        };
        let spool_id = self.create_spool_file(node, None).await?;
        let mut state = self.state.lock().unwrap();
        state.nodes.insert(
            node,
            Node {
                // `list` names it below, with the index that finds it.
                identity: Identity::Unnamed,
                lookups: 1,
                handles: 1,
                writers: u64::from(access == Access::Write),
                attributes: None,
                may_add: None,
                bytes: Bytes::Spooled(spool_id),
            },
        );
        list(&mut state, &self.rules, node, &parent_item, name);
        if let Err(error) = save_record(&mut state, spool_id) {
            unlist(&mut state, &self.rules, node);
            state.nodes.remove(&node);
            discard(&mut state, &self.room, spool_id);
            return Err(spool::map_io(error));
        }
        // A writer holds the upload back, and while the file is empty so does any writer in the mount (decision 0012). An empty file made on purpose, as by `touch`, still uploads once nothing in the mount is open for writing.
        upload::schedule(
            &mut state,
            &self.uploads,
            spool_id,
            Instant::now() + self.options.settle,
        );
        let attributes = spool_attributes(&state, node).unwrap();
        let handle = insert_handle(&mut state, Opened::File { node, access });
        Ok((
            Entry {
                node,
                name: name.to_string(),
                attributes,
            },
            handle,
        ))
    }

    /// Whether a new file named `name`, a name the OS sent, may go in `folder`, the item of the node `folder_node`. [`Provider::check_new_item`] answers for its remote name. A folder the provider marks read-only is [`VfsError::AccessDenied`], from the answer the folder holds, however old. A folder holding no answer (only the root) is asked once. When [`Provider::asks_may_add`] is true, the core then asks [`Provider::ask_may_add`] once and keeps a yes or a no for [`Options::may_add_ttl`]: a no, which the provider gives as access denied or not supported, is [`VfsError::AccessDenied`], and any other error lets the file be made. A name that stays on this computer never reaches the remote, so the remote's rules do not apply to it (decision 0005, choice 14).
    async fn check_new_file(
        &self,
        folder_node: NodeId,
        folder: &ItemId,
        name: &str,
    ) -> Result<(), VfsError> {
        let remote_name = unescape(name, &self.rules);
        if (self.spool()?.stays_local)(&remote_name) {
            return Ok(());
        }
        self.provider.check_new_item(folder, &remote_name)?;
        // Asking the provider at each new file would cost a round trip per save (decision 0011). Only the root can hold no answer: every other folder's node came from a listing, a lookup, or a change.
        let held = {
            let state = self.state.lock().unwrap();
            let Some(found) = state.nodes.get(&folder_node) else {
                return Err(VfsError::StaleHandle);
            };
            found
                .attributes
                .as_ref()
                .map(|(_, attributes)| attributes.read_only)
        };
        let read_only = match held {
            Some(read_only) => read_only,
            None => self.attributes(folder_node).await?.read_only,
        };
        if read_only {
            return Err(VfsError::AccessDenied);
        }
        // The mark comes from listings. A provider whose listings cannot say this answers the question instead (decision 0014).
        if !self.provider.asks_may_add() || self.may_add(folder_node, folder).await? {
            return Ok(());
        }
        Err(VfsError::AccessDenied)
    }

    /// Whether the account may add an item to `folder`, the item of the node `folder_node`: the provider's answer to [`Provider::ask_may_add`] while it is fresh ([`Options::may_add_ttl`]), or a new one. When the provider could not tell, the answer is yes and nothing is kept: the file is made, its upload gets the remote's answer, and the next new file asks again.
    async fn may_add(&self, folder_node: NodeId, folder: &ItemId) -> Result<bool, VfsError> {
        let (at, generation) = {
            let state = self.state.lock().unwrap();
            let Some(found) = state.nodes.get(&folder_node) else {
                return Err(VfsError::StaleHandle);
            };
            if let Some((held, may_add)) = found.may_add {
                if held.is_fresh(state.generation, self.options.may_add_ttl) {
                    return Ok(may_add);
                }
            }
            (Instant::now(), state.generation)
        };
        let may_add = match self.call(self.provider.ask_may_add(folder)).await {
            Ok(()) => true,
            // A read-only disk often answers not supported.
            Err(error) if error.refuses_for_good() => false,
            Err(_) => return Ok(true),
        };
        let asked = Asked {
            at,
            generation,
            answered: Instant::now(),
        };
        let mut state = self.state.lock().unwrap();
        // On a provider whose ids are paths, a rename during the call means the answer was about the old path.
        if !holds_id(&state, folder_node, folder) {
            return Ok(may_add);
        }
        let found = state.nodes.get_mut(&folder_node).unwrap();
        Ok(remember(&mut found.may_add, asked, may_add))
    }

    /// Closes a handle and drops the handle references it held. An unknown handle does nothing.
    pub fn release(&self, handle: HandleId) {
        let mut state = self.state.lock().unwrap();
        let Some(opened) = state.handles.remove(&handle) else {
            return;
        };
        // The last writer's close starts the settle time.
        if let Opened::File {
            node,
            access: Access::Write,
        } = &opened
        {
            let found = state.nodes.get_mut(node).unwrap();
            found.writers -= 1;
            if let (0, Bytes::Spooled(id)) = (found.writers, &found.bytes) {
                let id = *id;
                upload::schedule(
                    &mut state,
                    &self.uploads,
                    id,
                    Instant::now() + self.options.settle,
                );
                let _ = save_record(&mut state, id);
                // The sync thread puts the file on the disk, so this call never waits for it. A file that stays on this computer is deleted at the next mount, and a Finder copy makes one per file.
                if let (Some(syncs), Some(_)) = (&self.syncs, self.sends(&state, id)) {
                    let _ = syncs.send(state.spools[&id].path.clone());
                }
            }
            // The mount's last writer closed. Empty new files wait the settle time from now (decision 0012).
            if !upload::mount_has_writer(&state) {
                state.writers_closed = Some(Instant::now());
                self.uploads.notify_one();
            }
        }
        let nodes = match opened {
            Opened::File { node, .. } => vec![node],
            Opened::Folder { node, entries } => std::iter::once(node)
                .chain(entries.into_iter().map(|entry| entry.node))
                .collect(),
        };
        drop_handle_refs(&mut state, &self.room, nodes);
    }

    /// How much space the account has: the answer the core holds while it is fresh, or a new one from the provider.
    pub async fn space(&self) -> Result<Space, VfsError> {
        let (at, generation) = {
            let state = self.state.lock().unwrap();
            if let Some((held, space)) = state.space {
                if held.is_fresh(state.generation, self.options.space_ttl) {
                    return Ok(space);
                }
            }
            (Instant::now(), state.generation)
        };
        let space = self.call(self.provider.space()).await?;
        let asked = Asked {
            at,
            generation,
            answered: Instant::now(),
        };
        let mut state = self.state.lock().unwrap();
        Ok(remember(&mut state.space, asked, space))
    }

    /// Drops cached listings and makes every stored answer stale: attributes, space, and whether a folder takes new files. A call already in flight cannot put a fresh result back, and a listing in flight is not kept.
    pub fn refresh(&self) {
        let mut state = self.state.lock().unwrap();
        state.listings.clear();
        state.generation += 1;
    }

    /// The path of the item that the provider's public ID `reference` names, as this mount shows it: the names from the top of the mount down, escaped and with their ` (2)` suffixes, joined with `/`. The top of the mount is the empty path. `None` when the provider has the item but the mount shows it in no folder. An unknown reference is [`VfsError::NotFound`], or [`VfsError::AccessDenied`] for one the account may not see: see [`Provider::locate`].
    pub async fn locate(&self, reference: &str) -> Result<Option<String>, VfsError> {
        let Some(chain) = self.call(self.provider.locate(reference)).await? else {
            return Ok(None);
        };
        let mut folder = self.provider.root();
        let mut names = Vec::with_capacity(chain.len());
        for id in chain {
            let held = self
                .held_listing(&folder)
                .and_then(|listing| self.shown_name(&folder, &listing, &id));
            // A held listing can be older than the item, such as a file another client made a moment ago. One new listing settles it.
            let name = match held {
                Some(name) => name,
                None => {
                    let listing = self.ask_listing(&folder).await?;
                    let Some(name) = self.shown_name(&folder, &listing, &id) else {
                        return Ok(None);
                    };
                    name
                }
            };
            names.push(name);
            folder = id;
        }
        Ok(Some(names.join("/")))
    }

    /// What is at `path`: names as the mount shows them, joined with `/`, from the top of the mount. The empty path is the top. A name that is not there is [`VfsError::NotFound`], and a path through a file or a link [`VfsError::NotAFolder`]. It reads the listings the core holds while they are fresh, as a lookup does.
    pub async fn identify(&self, path: &str) -> Result<Identified, VfsError> {
        match self.item_at(path).await? {
            Some((id, _)) => Ok(Identified::Remote(self.provider.reference(&id))),
            None => Ok(Identified::New),
        }
    }

    /// The item at `path`, as [`Self::identify`] reads a path, and its kind. `None` for a file that is only in the spool.
    async fn item_at(&self, path: &str) -> Result<Option<(ItemId, Kind)>, VfsError> {
        let mut found = (self.provider.root(), Kind::Folder);
        if !path.is_empty() {
            let mut names = path.split('/').peekable();
            while let Some(name) = names.next() {
                let holder = self
                    .find(&found.0, name)
                    .await?
                    .1
                    .ok_or(VfsError::NotFound)?;
                // The core knows a file or a link is no folder: no listing is asked for it.
                if names.peek().is_some() && holder.kind() != Kind::Folder {
                    return Err(VfsError::NotAFolder);
                }
                match holder {
                    Holder::Item { item, .. } => found = (item.id, item.attributes.kind),
                    Holder::New { .. } => return Ok(None),
                }
            }
        }
        Ok(Some(found))
    }

    /// The remote's picture of the file at `path`, read as [`Self::identify`] reads a path, with `size` as the longer side the caller asks for. [`Provider::thumbnail`] is asked only when the remote has the file's current bytes: a folder or a link is [`Thumbnailed::NoPicture`], and a new file, a file with bytes in the spool, or a file a write is fetching is [`Thumbnailed::NotEligible`]. Reading the path can still list a folder, as a lookup does. The picture shows the bytes the remote had when it was asked, so a caller that keys it by the file's size and time reads those before it asks.
    pub async fn thumbnail(&self, path: &str, size: u32) -> Result<Thumbnailed, VfsError> {
        let Some((id, kind)) = self.item_at(path).await? else {
            return Ok(Thumbnailed::NotEligible);
        };
        if kind != Kind::File {
            return Ok(Thumbnailed::NoPicture);
        }
        if has_unsent_bytes(&self.state.lock().unwrap(), &id) {
            return Ok(Thumbnailed::NotEligible);
        }
        match self.call(self.provider.thumbnail(&id, size)).await? {
            Some(picture) => Ok(Thumbnailed::Picture(picture)),
            None => Ok(Thumbnailed::NoPicture),
        }
    }

    /// Copies the item at `from` to `to` with the provider's own copy, so no bytes pass through this computer. Both are paths read as [`Self::identify`] reads a path, and `to` ends with the copy's name. A folder copies as a new folder and a provider copy of each file inside it, at every depth. One place decides, before anything changes, whether the copy may use the provider's copy, and answers [`Copied::NotEligible`] when it may not: the provider has no copy, the mount takes no writes, the copy's name stays on this computer, the destination takes no new item there, a file has bytes the remote does not have or is only in the spool, or a link. The provider has no copy of a link, and a filesystem copy fails at the link, because a mount never makes one. The destination is checked first, so a copy that may not go there lists nothing of the source. A new file inside a folder whose name stays on this computer is left out: it never reaches the remote, and it is gone after an unmount (decision 0005, choice 14). An item already holding the name is [`VfsError::Conflict`].
    ///
    /// Which items are copied, and under which names, is fixed when they are listed, before anything is made, so a folder copied into itself copies what it held before. Each file copies the bytes the remote has when the provider copies it: a file edited after it was listed copies them, as a filesystem copy that read it just before the edit would. Each item is made under the changes lock, one at a time, so a long copy never holds up the mount's other changes for its whole length. A copy that fails partway removes what it made, by item ID and newest first, before it answers, so the caller removes nothing. An item already gone counts as removed. A folder that still holds an item stays, and so does a file with bytes in the spool, from an edit through the mount since the copy made it. Any other failed removal stops the removing with the older items still there: [`CopyFailed::left_part`] says so. An item whose make call got no answer stays too, because nothing tells it from another program's.
    pub async fn copy(&self, from: &str, to: &str) -> Result<Copied, CopyFailed> {
        if !self.provider.can_copy() || !self.writable() {
            return Ok(Copied::NotEligible);
        }
        let (folder_path, to_name) = to.rsplit_once('/').unwrap_or(("", to));
        let name = unescape(to_name, &self.rules);
        // A filesystem copy keeps a file under such a name on this computer.
        if (self.spool()?.stays_local)(&name) {
            return Ok(Copied::NotEligible);
        }

        let mut walked = Walked {
            vfs: self,
            nodes: Vec::new(),
        };
        let mut folder_node = Self::ROOT;
        if !folder_path.is_empty() {
            for step in folder_path.split('/') {
                let entry = self.lookup(folder_node, step).await?;
                walked.nodes.push(entry.node);
                if entry.attributes.kind != Kind::Folder {
                    return Err(VfsError::NotAFolder.into());
                }
                folder_node = entry.node;
            }
        }
        let folder = self.folder_of(folder_node)?;
        match self.check_new_file(folder_node, &folder, to_name).await {
            Ok(()) => {}
            // The destination takes no new item (decision 0011, #769), and a filesystem copy gets the same refusal from the mount.
            Err(VfsError::AccessDenied | VfsError::NotSupported) => {
                return Ok(Copied::NotEligible);
            }
            Err(error) => return Err(error.into()),
        }
        if self.find(&folder, to_name).await?.1.is_some() {
            return Err(VfsError::Conflict.into());
        }

        let Some((id, kind)) = self.item_at(from).await? else {
            return Ok(Copied::NotEligible);
        };
        let mut plan = vec![Planned {
            id,
            kind,
            name,
            folder: None,
        }];
        // A folder's items are added when the walk reaches the folder, so each comes after it.
        let mut at = 0;
        while at < plan.len() {
            let planned_id = plan[at].id.clone();
            // The provider has no copy of a link.
            if plan[at].kind == Kind::Link {
                return Ok(Copied::NotEligible);
            }
            if plan[at].kind == Kind::File {
                if has_unsent_bytes(&self.state.lock().unwrap(), &planned_id) {
                    return Ok(Copied::NotEligible);
                }
            } else {
                // Asked before the listing: a new file whose upload lands while the listing is on its way would be in neither.
                if self.holds_a_new_file_that_uploads(&self.state.lock().unwrap(), &planned_id) {
                    return Ok(Copied::NotEligible);
                }
                let listing = self.listing(&planned_id).await?;
                plan.extend(listing.remote.iter().map(|item| Planned {
                    id: item.id.clone(),
                    kind: item.attributes.kind,
                    name: item.name.clone(),
                    folder: Some(at),
                }));
            }
            at += 1;
        }

        let mut made: Vec<ItemId> = Vec::with_capacity(plan.len());
        // A failure here is this copy's to undo (#795). `made` holds only items whose make call answered, so an item the remote made without an answer stays: nothing else can tell it from another program's.
        if let Err(error) = async {
            for planned in &plan {
                let _changes = self.lock_changes().await?;
                let parent = match planned.folder {
                    Some(at) => made[at].clone(),
                    // Another change can take the name while the source is listed. Under the lock the make runs in, nothing can take it after this.
                    None => {
                        if self.find(&folder, to_name).await?.1.is_some() {
                            return Err(VfsError::Conflict);
                        }
                        folder.clone()
                    }
                };
                let (item, _) = match planned.kind {
                    Kind::Folder => {
                        self.make_item(&parent, self.provider.create_folder(&parent, &planned.name))
                            .await?
                    }
                    Kind::File => {
                        let work = self.provider.copy_file(&planned.id, &parent, &planned.name);
                        self.make_item(&parent, work).await?
                    }
                    Kind::Link => unreachable!("the plan answers NotEligible for a link"),
                };
                made.push(item.id);
            }
            Ok(())
        }
        .await
        {
            // Newest first: the plan puts a folder before its items, so each folder goes after what it holds.
            let mut left_part = false;
            for at in (0..made.len()).rev() {
                let parent = plan[at].folder.map_or(&folder, |index| &made[index]);
                let Ok(_changes) = self.lock_changes().await else {
                    left_part = true;
                    break;
                };
                // A file edited through the mount since the copy made it holds bytes only this computer has. It stays.
                if has_unsent_bytes(&self.state.lock().unwrap(), &made[at]) {
                    left_part = true;
                    continue;
                }
                match self.remove_item(parent, made[at].clone()).await {
                    Ok(()) | Err(VfsError::NotFound) => {}
                    // The folder still holds an item. It stays, and so do the folders above it.
                    Err(VfsError::NotEmpty) => left_part = true,
                    // The rest would most likely fail the same way, or each wait out the call limit.
                    Err(_) => {
                        left_part = true;
                        break;
                    }
                }
            }
            return Err(CopyFailed { error, left_part });
        }
        let shown = self
            .held_listing(&folder)
            .and_then(|listing| self.shown_name(&folder, &listing, &made[0]))
            .unwrap_or_else(|| to_name.to_string());
        Ok(Copied::To(if folder_path.is_empty() {
            shown
        } else {
            format!("{folder_path}/{shown}")
        }))
    }

    /// Makes an empty folder named `name` in `parent` and returns it. `name` is the name the OS sent. A name already in the listing, including a new file, is [`VfsError::Conflict`].
    pub async fn create_folder(&self, parent: NodeId, name: &str) -> Result<Entry, VfsError> {
        let _changes = self.lock_changes().await?;
        let parent_item = self.folder_of(parent)?;
        let remote_name = unescape(name, &self.rules);
        let (_, existing) = self.find(&parent_item, name).await?;
        if existing.is_some() {
            return Err(VfsError::Conflict);
        }
        let (created, asked) = self
            .make_item(
                &parent_item,
                self.provider.create_folder(&parent_item, &remote_name),
            )
            .await?;
        let mut state = self.state.lock().unwrap();
        let node = node_for(&mut state, created.id);
        set_place(&mut state, node, &parent_item, remote_name, created.name);
        let found_node = state.nodes.get_mut(&node).unwrap();
        found_node.lookups += 1;
        let attributes = remember(&mut found_node.attributes, asked, created.attributes);
        // The account just made this folder, so it may add to it. Without this, a copy of a tree would ask about every folder it makes (decision 0014).
        remember(&mut found_node.may_add, asked, true);
        Ok(Entry {
            node,
            name: name.to_string(),
            attributes,
        })
    }

    /// Removes `name` from `parent`. `kind` is what the OS call removes: [`Kind::Folder`] for rmdir, and [`Kind::File`] for unlink, which also removes a link. The wrong kind is [`VfsError::IsAFolder`] or [`VfsError::NotAFolder`]. A new file is found in the folder listing and removed from the spool, with no change call. A folder that holds a new file whose bytes go to the remote is [`VfsError::NotEmpty`]. New files under names that stay on this computer go with the folder.
    pub async fn remove(&self, parent: NodeId, name: &str, kind: Kind) -> Result<(), VfsError> {
        let _changes = self.lock_changes().await?;
        let parent_item = self.folder_of(parent)?;
        let (_, found) = self.find(&parent_item, name).await?;
        let Some(found) = found else {
            return Err(VfsError::NotFound);
        };
        if found.kind() == Kind::Folder && kind != Kind::Folder {
            return Err(VfsError::IsAFolder);
        }
        if found.kind() != Kind::Folder && kind == Kind::Folder {
            return Err(VfsError::NotAFolder);
        }
        let item = match found {
            Holder::New { node, .. } => {
                unname(
                    &mut self.state.lock().unwrap(),
                    &self.rules,
                    &self.room,
                    node,
                );
                return Ok(());
            }
            Holder::Item { item, .. } => item,
        };
        self.remove_item(&parent_item, item.id).await
    }

    /// Removes the remote item `id` from the folder `parent`. The caller holds the changes lock. A folder that holds a new file whose bytes go to the remote is [`VfsError::NotEmpty`].
    async fn remove_item(&self, parent: &ItemId, id: ItemId) -> Result<(), VfsError> {
        {
            let mut state = self.state.lock().unwrap();
            // The remote does not know the new files in a folder, so it would remove the folder and lose them. Names that stay on this computer are the exception: they go with the folder (`mark_removed`). Answering "not empty" for them would make macOS remove them and try again, and that retry can stall inside macOS or macFUSE (#845).
            if self.holds_a_new_file_that_uploads(&state, &id) {
                return Err(VfsError::NotEmpty);
            }
            // A replace that answered after the remove would find the item gone and make it again. The file is not tried again while the remove can still be running: the call time limit bounds it.
            if let Some(spool_id) =
                state
                    .by_item
                    .get(&id)
                    .and_then(|node| match state.nodes[node].bytes {
                        Bytes::Spooled(spool_id) => Some(spool_id),
                        _ => None,
                    })
            {
                upload::stop_attempt(&mut state, spool_id);
                upload::schedule(
                    &mut state,
                    &self.uploads,
                    spool_id,
                    Instant::now() + self.options.call_timeout,
                );
            }
        }
        let unsettled = Unsettled {
            vfs: self,
            folders: vec![parent.clone()],
            settled: false,
        };
        self.call(self.provider.remove(&id, parent)).await?;
        let mut state = unsettled.confirmed();
        self.change_listing(&mut state, parent, None, |remote| {
            remote.retain(|listed| listed.id != id)
        });
        self.mark_removed(&mut state, id);
        Ok(())
    }

    /// Renames `name` in `parent` to `new_name` in `new_parent`. The names are the names the OS sent, and the provider gets `new_name` unescaped: moving a duplicate shown as `a (2).txt` names the remote item `a (2).txt`. `if_exists` says what to do when `new_name` is taken. A file and a link may replace each other, as `rename(2)` allows. A folder over anything that is not a folder is [`VfsError::NotAFolder`], and anything that is not a folder over a folder is [`VfsError::IsAFolder`]. A rename of an item onto a name that another item in the destination also holds on the remote is [`VfsError::Conflict`]. A new file renamed over a file keeps its own node and bytes and takes that file's id. A new file renamed over a link removes the link first, then takes the name as a new file, because a link has no bytes for it to take. A new file renamed over a file the provider marks read-only is [`VfsError::AccessDenied`], and nothing is spooled for that file. Replacing a folder that holds a new file whose bytes go to the remote is [`VfsError::NotEmpty`]. New files under names that stay on this computer go with the folder. On a provider whose ids are paths, a rename moves every node, new file, and place at or under the old path to the new one. A new file renamed or moved to a name the remote cannot hold there is the error [`Provider::check_new_item`] gives, and one moved into a folder the provider marks read-only, or the provider's answer to [`Provider::ask_may_add`] is no, is [`VfsError::AccessDenied`]. Nothing changes in either case, unless the new file takes a file's place or its new name stays on this computer.
    pub async fn rename(
        &self,
        parent: NodeId,
        name: &str,
        new_parent: NodeId,
        new_name: &str,
        if_exists: IfExists,
    ) -> Result<(), VfsError> {
        let _changes = self.lock_changes().await?;
        let from = self.folder_of(parent)?;
        let to = self.folder_of(new_parent)?;
        let (_, source) = self.find(&from, name).await?;
        let Some(source) = source else {
            return Err(VfsError::NotFound);
        };
        if from == to && new_name == source.name() {
            return match if_exists {
                IfExists::Replace => Ok(()),
                IfExists::Refuse => Err(VfsError::Conflict),
            };
        }
        let (destination, target) = self.find(&to, new_name).await?;
        // A holder that is the source itself, as in a case-only rename under a key that folds case, is no target.
        let target = target.filter(|target| match (&source, target) {
            (Holder::New { node: left, .. }, Holder::New { node: right, .. }) => left != right,
            (Holder::Item { item: left, .. }, Holder::Item { item: right, .. }) => {
                left.id != right.id
            }
            _ => true,
        });
        if let Some(target) = &target {
            if if_exists == IfExists::Refuse {
                return Err(VfsError::Conflict);
            }
            if source.kind() == Kind::Folder && target.kind() != Kind::Folder {
                return Err(VfsError::NotAFolder);
            }
            if source.kind() != Kind::Folder && target.kind() == Kind::Folder {
                return Err(VfsError::IsAFolder);
            }
        }
        let source = match source {
            Holder::New { node, .. } => {
                return self
                    .rename_new(node, new_parent, &to, new_name, target, destination.asked)
                    .await;
            }
            Holder::Item { item, .. } => item,
        };
        let remote_name = unescape(new_name, &self.rules);
        let replace = match &target {
            Some(Holder::Item { item, .. }) => Some(item.id.clone()),
            _ => None,
        };
        // The remote does not know the new files in a folder, so it would replace the folder and lose them.
        if let Some(replace) = &replace {
            if self.holds_a_new_file_that_uploads(&self.state.lock().unwrap(), replace) {
                return Err(VfsError::NotEmpty);
            }
        }
        // Google Drive can hold one name twice in a folder. With another holder left, the moved item keeps `new_name` only while the OS holds it or the core holds the folder's listing: after that, `unique_names` gives the name to the one with the lower ID.
        let new_key = (self.rules.key)(new_name);
        let held_by_another = destination.remote.iter().any(|item| {
            item.id != source.id
                && replace.as_ref() != Some(&item.id)
                && (self.rules.key)(&escape(&item.name, &self.rules)) == new_key
        });
        if held_by_another {
            return Err(VfsError::Conflict);
        }
        // A second owner of the cached list would make `change_listing` copy it under the state lock.
        drop(destination);
        let (at, generation) = {
            let state = self.state.lock().unwrap();
            (Instant::now(), state.generation)
        };
        let unsettled = Unsettled {
            vfs: self,
            folders: vec![from.clone(), to.clone()],
            settled: false,
        };
        let moved = self
            .call(
                self.provider
                    .rename(&source.id, &from, &to, &remote_name, replace.as_ref()),
            )
            .await?;
        let asked = Asked {
            at,
            generation,
            answered: Instant::now(),
        };
        let mut state = unsettled.confirmed();
        // The moved node's place is the name the OS holds it under, and the listings rebuilt below keep that name, so the place changes first.
        // The replaced item goes first: a provider whose ids are paths gives the moved item the replaced item's path.
        match target {
            Some(Holder::Item { item, .. }) => self.mark_removed(&mut state, item.id),
            Some(Holder::New { node, .. }) => unname(&mut state, &self.rules, &self.room, node),
            None => {}
        }
        if moved.id != source.id {
            self.move_paths(&mut state, &source.id, &moved.id);
        }
        if let Some(node) = state.by_item.get(&moved.id).copied() {
            set_place(&mut state, node, &to, remote_name, moved.name.clone());
            let found = state.nodes.get_mut(&node).unwrap();
            remember(&mut found.attributes, asked, moved.attributes.clone());
            // The new name can move the file into or out of the names that stay local, so the uploader looks at it again. It is also a reason to send a refused file again.
            if let Bytes::Spooled(spool_id) = found.bytes {
                upload::try_again(
                    &mut state,
                    &self.uploads,
                    spool_id,
                    Instant::now() + self.options.settle,
                );
            }
        }
        if from != to {
            self.change_listing(&mut state, &from, None, |remote| {
                remote.retain(|item| item.id != source.id)
            });
        }
        // The moved item takes the name it was given, not the one the old listing showed it under, also when no node holds it.
        self.change_listing(&mut state, &to, Some(&source.id), |remote| {
            remote.retain(|item| {
                item.id != source.id && item.id != moved.id && replace.as_ref() != Some(&item.id)
            });
            remote.push(moved.clone());
        });
        Ok(())
    }

    /// [`folder_id`], under the state lock.
    fn folder_of(&self, node: NodeId) -> Result<ItemId, VfsError> {
        folder_id(&self.state.lock().unwrap(), node)
    }

    /// Runs one provider call inside the mount's limits. Dropping the returned future cancels the call.
    async fn call<T>(
        &self,
        work: impl Future<Output = Result<T, VfsError>>,
    ) -> Result<T, VfsError> {
        let limited = async {
            let _permit = self.permits.acquire().await.expect("never closed");
            work.await
        };
        let result = tokio::time::timeout(self.options.call_timeout, limited)
            .await
            .unwrap_or(Err(VfsError::TimedOut));
        if let Some(watcher) = &self.watcher {
            watcher(result.as_ref().err());
        }
        result
    }

    /// `create`, `create_folder`, `remove`, `rename`, `discard_unsent`, and each item of a `copy` take this. A copy takes it for one item at a time. A wait that runs out is [`VfsError::TimedOut`].
    async fn lock_changes(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, VfsError> {
        tokio::time::timeout(self.options.call_timeout, self.changes.lock())
            .await
            .map_err(|_| VfsError::TimedOut)
    }

    /// Runs `work`, a provider call that makes one item in `folder`, and shows the item in the folder's listing at once. On a provider whose ids are paths, the item takes its path. Returns the item and when the call was asked.
    async fn make_item(
        &self,
        folder: &ItemId,
        work: impl Future<Output = Result<Item, VfsError>>,
    ) -> Result<(Item, Asked), VfsError> {
        let (at, generation) = {
            let state = self.state.lock().unwrap();
            (Instant::now(), state.generation)
        };
        let unsettled = Unsettled {
            vfs: self,
            folders: vec![folder.clone()],
            settled: false,
        };
        let created = self.call(work).await?;
        let asked = Asked {
            at,
            generation,
            answered: Instant::now(),
        };
        let mut state = unsettled.confirmed();
        self.change_listing(&mut state, folder, None, |remote| {
            remote.retain(|item| item.id != created.id);
            remote.push(created.clone());
        });
        // The item is new, so a listing or a node at or under its path belonged to an item another client had there.
        self.take_path(&mut state, &created.id);
        Ok((created, asked))
    }

    /// The holder of `name` in `folder`, as the mount shows it, and the listing it was found in. A lookup and every change resolve a name here, so they always agree on which item a name means.
    async fn find(
        &self,
        folder: &ItemId,
        name: &str,
    ) -> Result<(Listing, Option<Holder>), VfsError> {
        let listing = self.listing(folder).await?;
        let state = self.state.lock().unwrap();
        let holder = resolve(&state, &self.rules, folder, &listing, name);
        Ok((listing, holder))
    }

    /// The name the item `id` shows under in `folder`, from `listing` with this mount's new files laid over it, as a lookup sees it.
    fn shown_name(&self, folder: &ItemId, listing: &Listing, id: &ItemId) -> Option<String> {
        let state = self.state.lock().unwrap();
        let items = shown_items(&state, &self.rules, folder, listing);
        items
            .iter()
            .find(|item| item.id == *id)
            .map(|item| item.name.clone())
    }

    /// The listing of `folder` the core holds, while it is fresh.
    fn held_listing(&self, folder: &ItemId) -> Option<Listing> {
        let ttl = self.options.listing_ttl;
        let state = self.state.lock().unwrap();
        let held = state.listings.get(folder)?;
        held.asked
            .is_fresh(state.generation, ttl)
            .then(|| held.clone())
    }

    /// A new listing of `folder` from the provider. The core keeps it, unless a refresh, a later listing, a change of the folder, or a path change that covers it came after it was asked for.
    async fn ask_listing(&self, folder: &ItemId) -> Result<Listing, VfsError> {
        let ttl = self.options.listing_ttl;
        let (at, generation) = {
            let state = self.state.lock().unwrap();
            (Instant::now(), state.generation)
        };
        let remote = self.call(self.provider.list(folder)).await?;
        let asked = Asked {
            at,
            generation,
            answered: Instant::now(),
        };
        // Only the names the items keep are read under the lock: building the listing of a big folder takes a while. The held listing gives the names the OS saw, new files laid over it included.
        let last_shown = {
            let state = self.state.lock().unwrap();
            let before = state
                .listings
                .get(folder)
                .map_or_else(HashMap::new, |held| {
                    shown_names(held, &shown_items(&state, &self.rules, folder, held))
                });
            last_shown(&state, &self.rules, folder, &remote, &before)
        };
        let listing = Listing::new(
            asked,
            Arc::new(remote),
            &self.rules,
            self.provider.as_ref(),
            &last_shown,
        );
        let mut state = self.state.lock().unwrap();
        let later = state
            .listings
            .get(folder)
            .is_some_and(|held| held.asked.at > at);
        let changed = state
            .changed
            .get(folder)
            .is_some_and(|changed| *changed >= at);
        let paths = state.paths_changed.is_some_and(|changed| changed >= at);
        if state.generation != generation || later || changed || paths {
            return Ok(listing);
        }
        if state.listings.len() >= self.options.max_listings {
            state
                .listings
                .retain(|_, held| held.asked.answered.elapsed() < ttl);
        }
        if state.listings.len() >= self.options.max_listings {
            let oldest = state
                .listings
                .iter()
                .min_by_key(|(_, held)| held.asked.answered);
            if let Some(oldest) = oldest.map(|(id, _)| id.clone()) {
                state.listings.remove(&oldest);
            }
        }
        if state.listings.len() < self.options.max_listings {
            state.listings.insert(folder.clone(), listing.clone());
        }
        Ok(listing)
    }

    async fn listing(&self, folder: &ItemId) -> Result<Listing, VfsError> {
        match self.held_listing(folder) {
            Some(held) => Ok(held),
            None => self.ask_listing(folder).await,
        }
    }

    /// Whether `node` may be opened for write or cut: the mount has a spool, the node is a file by [`held_kind`], and the provider has not marked that file read-only. A link is [`VfsError::NotSupported`]: a link opens for reading only. A node with no answer is [`VfsError::StaleHandle`]: this asks the provider nothing. A read-only file is [`VfsError::AccessDenied`].
    fn check_writable(&self, node: NodeId) -> Result<(), VfsError> {
        self.spool()?;
        let state = self.state.lock().unwrap();
        let Some(found) = state.nodes.get(&node) else {
            return Err(VfsError::StaleHandle);
        };
        // Every node but the root came from a listing, a lookup, or a change, which each store an answer.
        match held_kind(node, found) {
            Some(Kind::File) if read_only(found) => Err(VfsError::AccessDenied),
            Some(Kind::File) => Ok(()),
            Some(Kind::Folder) => Err(VfsError::IsAFolder),
            Some(Kind::Link) => Err(VfsError::NotSupported),
            None => Err(VfsError::StaleHandle),
        }
    }

    /// One write or truncate.
    async fn edit(&self, node: NodeId, edit: Edit) -> Result<(), VfsError> {
        loop {
            let bytes = {
                let state = self.state.lock().unwrap();
                let Some(found) = state.nodes.get(&node) else {
                    return Err(VfsError::StaleHandle);
                };
                found.bytes.clone()
            };
            match bytes {
                Bytes::Spooled(id) => match self.apply(id, &edit).await {
                    // A confirmed upload deleted the spool file and left the node clean, so the next pass fetches it again.
                    Err(VfsError::StaleHandle)
                        if !upload::node_holds(&self.state.lock().unwrap(), id) => {}
                    other => return other,
                },
                Bytes::Fetching(lock) => {
                    // Held until this arm ends, so the next look runs after the fetch publishes or gives up.
                    let _guard = lock.lock().await;
                }
                Bytes::Clean => {
                    if let Fetched::Published = self.fetch(node, &edit).await? {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Copies the remote bytes `edit` needs into a new spool file, applies `edit`, and publishes the file. [`Fetched::Replaced`] means this fetch did not publish, and the caller looks at the node again.
    async fn fetch(&self, node: NodeId, edit: &Edit) -> Result<Fetched, VfsError> {
        // A write needs the whole remote file. A truncate needs only the bytes it keeps, so a cut to zero fetches nothing.
        let needed = match edit {
            Edit::Write { .. } => u64::MAX,
            Edit::SetLen(size) => *size,
        };
        let limit = self.spool()?.limit;
        // An edit that ends past the whole spool fails before any provider call.
        if edit.end() > limit {
            return Err(VfsError::NoSpace);
        }
        // The fetch claims the node before its first provider call, so a burst of first writes asks the provider once.
        let (held, item, fresh, held_revision, at, generation) = {
            let mut state = self.state.lock().unwrap();
            let generation = state.generation;
            let Some(found) = state.nodes.get_mut(&node) else {
                return Err(VfsError::StaleHandle);
            };
            if !matches!(found.bytes, Bytes::Clean) {
                return Ok(Fetched::Replaced);
            }
            let Some(item) = found.identity.remote_id().cloned() else {
                return Err(VfsError::StaleHandle);
            };
            let fresh = found
                .attributes
                .as_ref()
                .filter(|(held, _)| held.is_fresh(generation, self.options.attributes_ttl))
                .map(|(_, attributes)| attributes.clone());
            let held_revision = found
                .attributes
                .as_ref()
                .and_then(|(_, attributes)| attributes.revision.clone());
            let fetch_lock = Arc::new(tokio::sync::Mutex::new(()));
            let held = fetch_lock.clone().try_lock_owned().unwrap();
            found.bytes = Bytes::Fetching(fetch_lock);
            (held, item, fresh, held_revision, Instant::now(), generation)
        };
        let mut attempt = FetchAttempt {
            vfs: self,
            node,
            spool: None,
            _held: held,
        };
        // A copy bases the spool on the revision of the bytes it copies, so it asks for the item before it reads when the held answer is stale. A revision taken before the read can only cause a needless conflict copy, never a lost edit.
        let fresh = match fresh {
            None if needed > 0 => {
                let answer = self.call(self.provider.item(&item)).await;
                let asked = Asked {
                    at,
                    generation,
                    answered: Instant::now(),
                };
                let mut state = self.state.lock().unwrap();
                // The node's path moved while this call waited, so the answer, or the error, is about the old path.
                if !holds_id(&state, node, &item) {
                    return Ok(Fetched::Replaced);
                }
                let found = state.nodes.get_mut(&node).unwrap();
                Some(remember(&mut found.attributes, asked, answer?.attributes))
            }
            fresh => fresh,
        };
        // The answer can be newer than the one the open checked, and the remote would refuse these bytes.
        if fresh
            .as_ref()
            .is_some_and(|attributes| attributes.read_only)
        {
            return Err(VfsError::AccessDenied);
        }
        // A cut to zero copies nothing, so it keeps the revision the node holds, however old.
        let base = match needed {
            0 => held_revision,
            _ => fresh
                .as_ref()
                .and_then(|attributes| attributes.revision.clone()),
        };
        // A file the spool could never hold fails before the download, not after. A size counts only while fresh: the remote file may have shrunk.
        let stored = fresh.map_or(0, |attributes| attributes.size);
        if stored.min(needed) > limit {
            return Err(VfsError::NoSpace);
        }
        let spool_id = self.create_spool_file(node, base).await?;
        attempt.spool = Some(spool_id);
        let mut offset = 0;
        while offset < needed {
            let length = u64::from(PIECE).min(needed - offset) as u32;
            let data = match self.call(self.provider.read(&item, offset, length)).await {
                Ok(data) => data,
                Err(_) if !holds_id(&self.state.lock().unwrap(), node, &item) => {
                    return Ok(Fetched::Replaced);
                }
                Err(error) => return Err(error),
            };
            let read = data.len() as u64;
            let data = Arc::new(data);
            self.apply(spool_id, &Edit::Write { offset, data }).await?;
            offset += read;
            if read < u64::from(length) {
                break;
            }
        }
        self.apply(spool_id, edit).await?;
        let mut state = self.state.lock().unwrap();
        // A rename can move the node's path while the pieces are read, and bytes from two paths are never published.
        let published = holds_id(&state, node, &item)
            && matches!(
                state.nodes.get(&node).map(|found| &found.bytes),
                Some(Bytes::Fetching(_))
            );
        attempt.spool = None;
        if !published {
            discard(&mut state, &self.room, spool_id);
            return Ok(Fetched::Replaced);
        }
        state.nodes.get_mut(&node).unwrap().bytes = Bytes::Spooled(spool_id);
        if let Err(error) = save_record(&mut state, spool_id) {
            discard(&mut state, &self.room, spool_id);
            if let Some(found) = state.nodes.get_mut(&node) {
                found.bytes = Bytes::Clean;
            }
            return Err(spool::map_io(error));
        }
        upload::schedule(
            &mut state,
            &self.uploads,
            spool_id,
            Instant::now() + self.options.settle,
        );
        Ok(Fetched::Published)
    }

    /// Reserves room, then runs the edit on the spool file. The edit lock is not held while this waits for room, and one edit waits at most the call time limit. A spool file that is gone, because its node went away, is [`VfsError::StaleHandle`].
    async fn apply(&self, id: SpoolId, edit: &Edit) -> Result<(), VfsError> {
        let deadline = Instant::now() + self.options.call_timeout;
        let Some(edits) = self
            .state
            .lock()
            .unwrap()
            .spools
            .get(&id)
            .map(|spool| Arc::clone(&spool.edits))
        else {
            return Err(VfsError::StaleHandle);
        };
        let limit = self.spool()?.limit;
        let end = edit.end();
        let (path, before, guard) = loop {
            // Enabled before the room check, so a wake-up that lands between the check and the wait is not lost.
            let notified = self.room.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            let guard = Arc::clone(&edits).lock_owned().await;
            {
                let mut state = self.state.lock().unwrap();
                let (growth, path, before) = {
                    let Some(spool) = state.spools.get(&id) else {
                        return Err(VfsError::StaleHandle);
                    };
                    (
                        end.saturating_sub(spool.size),
                        spool.path.clone(),
                        spool.size,
                    )
                };
                // An edit that adds no bytes always fits: after a remount the adopted files can hold more than a smaller new limit, and a cut or an overwrite must still work.
                if growth == 0 || state.spool_used + growth <= limit {
                    state.spool_used += growth;
                    state.spools.get_mut(&id).unwrap().reserved = growth;
                    // A fetch's own writes land before the node holds the spool file, and do not count as a change of the file the node shows.
                    if upload::node_holds(&state, id) {
                        upload::bytes_changed(&mut state, id);
                        state.spools.get_mut(&id).unwrap().editing = true;
                    }
                    break (path, before, guard);
                }
                // No wait makes room for a file larger than the whole spool.
                if end > limit {
                    return Err(VfsError::NoSpace);
                }
            }
            drop(guard);
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return Err(VfsError::NoSpace);
            }
        };
        let state = Arc::clone(&self.state);
        let room = Arc::clone(&self.room);
        let uploads = Arc::clone(&self.uploads);
        let settle = self.options.settle;
        let edit = edit.clone();
        // The disk call owns the edit lock and does its own accounting, so a caller that is cancelled does not end the edit before the disk does.
        let joined = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let result = match &edit {
                Edit::Write { offset, data } => spool::write_all_at(&path, data, *offset),
                Edit::SetLen(size) => spool::set_len(&path, *size),
            };
            let length = match (&result, &edit) {
                (Ok(()), Edit::Write { .. }) => before.max(end),
                (Ok(()), Edit::SetLen(size)) => *size,
                (Err(_), _) => std::fs::metadata(&path).map_or(before, |metadata| metadata.len()),
            };
            account(&state, &room, &uploads, settle, id, length);
            result.map_err(spool::map_io)
        })
        .await;
        match joined {
            Ok(result) => result,
            Err(error) => Err(VfsError::Other(error.to_string())),
        }
    }

    /// A new empty file in the spool folder for `node`, based on the remote revision `base`, recorded in the state, and its number. A number a file from an earlier mount holds is skipped.
    async fn create_spool_file(
        &self,
        node: NodeId,
        base: Option<Revision>,
    ) -> Result<SpoolId, VfsError> {
        let spool = self.spool()?;
        loop {
            let number = self
                .next_spool
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = spool.folder.join(number.to_string());
            let opened = path.clone();
            match tokio::task::spawn_blocking(move || spool::create_named(&opened)).await {
                Ok(Ok(())) => {
                    let id = SpoolId(number);
                    let file = SpoolFile {
                        path,
                        size: 0,
                        reserved: 0,
                        modified: SystemTime::now(),
                        edits: Arc::new(tokio::sync::Mutex::new(())),
                        node,
                        base,
                        version: 0,
                        editing: false,
                        due: Instant::now(),
                        attempt: None,
                        failure: None,
                        sent: Sent::Never,
                        written: None,
                    };
                    let mut state = self.state.lock().unwrap();
                    state.spools.insert(id, file);
                    let _ = save_record(&mut state, id);
                    return Ok(id);
                }
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Ok(Err(error)) => return Err(spool::map_io(error)),
                Err(error) => return Err(VfsError::Other(error.to_string())),
            }
        }
    }

    /// Renames a new file. Its name and bytes stay in the spool. When it takes a new place, the core checks the new folder as it does for a create, which can ask the provider. A new file renamed over a file takes that file's id, so its bytes become the file's next bytes and the file keeps its id (decision 0005, choice 9). A new file renamed over a link removes the link first, then takes the name as a new file, because a link has no bytes for it to take. The node the file had is retired. A spooled handle on it reads its own bytes. On a provider whose ids stay with their items, a clean handle on it reads the item by id, so it reads the new bytes once they upload. On a provider whose ids are paths, a clean handle on it is [`VfsError::StaleHandle`] at once. A file the provider marks read-only is [`VfsError::AccessDenied`]: the new file stays as it is. A new file that does not take a file's id fails first with the error [`Provider::check_new_item`] gives for its new folder and name, or with [`VfsError::AccessDenied`] when that folder is marked read-only, or the provider's answer to [`Provider::ask_may_add`] is no, and nothing changes, unless its new name stays on this computer.
    async fn rename_new(
        &self,
        node: NodeId,
        new_parent: NodeId,
        to: &ItemId,
        new_name: &str,
        target: Option<Holder>,
        asked: Asked,
    ) -> Result<(), VfsError> {
        let target = match target {
            // A link has no bytes for the new file to take, so the link goes and the new file takes the name as a new file. A refused name, or a failed remove, leaves the new file where it was.
            Some(Holder::Item { item, .. }) if item.attributes.kind == Kind::Link => {
                self.check_new_file(new_parent, to, new_name).await?;
                self.remove_item(to, item.id).await?;
                None
            }
            // A file: the new file takes its id and place, which the remote already holds.
            Some(file @ Holder::Item { .. }) => Some(file),
            // Any other rename gives the new file a place of its own.
            target => {
                self.check_new_file(new_parent, to, new_name).await?;
                target
            }
        };
        let mut state = self.state.lock().unwrap();
        // A new file is always spooled.
        let Bytes::Spooled(spool_id) = state.nodes[&node].bytes else {
            unreachable!("a new file has a spool file");
        };
        match target {
            Some(Holder::Item { item, name }) => {
                // The latest answer the core holds about the item: its node's own, or the listing's when that is newer. The new file goes on from those facts (choice 9: the revision the core holds at the rename). The same answer decides a read-only refusal.
                let target_node = node_for(&mut state, item.id.clone());
                let held = &mut state.nodes.get_mut(&target_node).unwrap().attributes;
                remember(held, asked, item.attributes.clone());
                let held = held.clone();
                if read_only(&state.nodes[&target_node]) {
                    // `node_for` may have just made this node. It must not stay behind a refusal that changed nothing.
                    drop_unreferenced(&mut state, &self.room, target_node);
                    return Err(VfsError::AccessDenied);
                }
                self.mark_removed(&mut state, item.id.clone());
                unlist(&mut state, &self.rules, node);
                state.nodes.get_mut(&node).unwrap().identity = Identity::Item {
                    id: item.id.clone(),
                    place: Some(Place {
                        folder: to.clone(),
                        name: unescape(&name, &self.rules),
                        remote: Some(item.name.clone()),
                    }),
                };
                state.by_item.insert(item.id, node);
                state.spools.get_mut(&spool_id).unwrap().base = held
                    .as_ref()
                    .and_then(|(_, attributes)| attributes.revision.clone());
                state.nodes.get_mut(&node).unwrap().attributes = held;
            }
            replaced => {
                if let Some(Holder::New { node: other, .. }) = replaced {
                    unname(&mut state, &self.rules, &self.room, other);
                }
                unlist(&mut state, &self.rules, node);
                list(&mut state, &self.rules, node, to, new_name);
            }
        }
        // The name is part of what a create sends, so a try that already started stops and the file waits again. A new name is also a reason to send a refused file again.
        upload::send_again(
            &mut state,
            &self.uploads,
            spool_id,
            Instant::now() + self.options.settle,
        );
        Ok(())
    }

    /// Edits the cached listing of `folder`, if one is held, so this mount's own change shows without asking the provider. Every item keeps the name the OS saw it under, new files laid over the listing included, except `renamed`, which this change gave a new name.
    fn change_listing(
        &self,
        state: &mut State,
        folder: &ItemId,
        renamed: Option<&ItemId>,
        edit: impl FnOnce(&mut Vec<Item>),
    ) {
        let Some(listing) = state.listings.remove(folder) else {
            return;
        };
        let mut before = shown_names(&listing, &shown_items(state, &self.rules, folder, &listing));
        if let Some(renamed) = renamed {
            before.remove(renamed);
        }
        let mut remote = listing.remote;
        edit(Arc::make_mut(&mut remote));
        let last_shown = last_shown(state, &self.rules, folder, &remote, &before);
        let listing = Listing::new(
            listing.asked,
            remote,
            &self.rules,
            self.provider.as_ref(),
            &last_shown,
        );
        state.listings.insert(folder.clone(), listing);
    }

    /// Whether `folder` holds a new file whose bytes go to the remote, so removing or replacing the folder there would lose it. A new file under a name that stays on this computer (decision 0005, choice 14) does not count: the remote never holds it.
    fn holds_a_new_file_that_uploads(&self, state: &State, folder: &ItemId) -> bool {
        state.new_files.get(folder).is_some_and(|files| {
            files
                .values()
                .any(|&node| self.unsent_spool(state, node).is_some())
        })
    }

    /// The item at `id` is gone. Its new files under names that stay on this computer (decision 0005, choice 14) go with it: the remote never held them. On a provider whose ids are paths, so do those in every folder under its path, which are kept by path even after the OS forgets the folder's node. A new file whose bytes go to the remote keeps its place, so its bytes still upload.
    fn retire_local_new_files(&self, state: &mut State, id: &ItemId) {
        let local_nodes: Vec<NodeId> = state
            .new_files
            .iter()
            .filter(|(folder, _)| {
                if self.paths {
                    under(folder, id).is_some()
                } else {
                    *folder == id
                }
            })
            .flat_map(|(_, files)| files.values().copied())
            .filter(|&node| self.unsent_spool(state, node).is_none())
            .collect();
        for node in local_nodes {
            unname(state, &self.rules, &self.room, node);
        }
    }

    /// This mount removed `id`, or replaced it by a rename. The node that held it is retired: it keeps the id for its open handles on a provider whose ids stay with their items, and keeps none on a provider whose ids are paths, where the listings at and under `id` are dropped too. Its bytes go nowhere.
    fn mark_removed(&self, state: &mut State, id: ItemId) {
        self.retire_local_new_files(state, &id);
        if let Some(node) = state.by_item.remove(&id) {
            state.nodes.get_mut(&node).unwrap().identity =
                Identity::Removed((!self.paths).then(|| id.clone()));
            if let Bytes::Spooled(spool_id) = state.nodes[&node].bytes {
                upload::stop_attempt(state, spool_id);
                let _ = save_record(state, spool_id);
            }
            drop_unreferenced(state, &self.room, node);
        }
        if self.paths {
            forget_paths(state, &id);
        }
    }

    /// On a provider whose ids are paths, this mount is about to give `path` to a node: a folder it made, a file an upload made, or the new path of a rename. The listings at and under it are dropped. A node that still holds the path, or one inside it, was left there by another client's change. A spooled one whose bytes upload becomes a new file beside it, named as a conflict copy, so its unsent bytes still upload and never overwrite what is at the path now (decision 0005, choices 7 and 8). Any other one, clean or under a name that stays on this computer, is retired with no id. A new file under a name that stays on this computer, in a folder at or under the path, is retired too.
    fn take_path(&self, state: &mut State, path: &ItemId) {
        if !self.paths {
            return;
        }
        forget_paths(state, path);
        self.retire_local_new_files(state, path);
        for (id, node) in held_under(state, path) {
            let Some((spool_id, place)) = self.unsent_spool(state, node) else {
                self.mark_removed(state, id);
                continue;
            };
            state.by_item.remove(&id);
            let copy = upload::stamped_name(&place.name, "conflict", chrono::Local::now());
            list(
                state,
                &self.rules,
                node,
                &place.folder,
                &escape(&copy, &self.rules),
            );
            let spool = state.spools.get_mut(&spool_id).unwrap();
            spool.base = None;
            spool.sent = Sent::Never;
            upload::send_again(
                state,
                &self.uploads,
                spool_id,
                Instant::now() + self.options.settle,
            );
        }
    }

    /// A rename moved the item at `from` to `to`. On a provider whose ids are paths, every path inside the item moved with it. On any other provider only the item's own id changed, as Google Drive's does for a file moved between My Drive and a shared drive. Moves each node, each new file's folder, and each place at or under `from` to the same place under `to`. A spooled file whose id or folder moved stops its try, because the try sends to the old path, and is sent again to the new one, as a renamed file is. On a provider whose ids are paths, the listings at and under both paths are dropped: the item's own come again from the provider at their new paths.
    fn move_paths(&self, state: &mut State, from: &ItemId, to: &ItemId) {
        if self.paths {
            forget_paths(state, from);
        }
        // What is at or under `to` belonged to the item the rename replaced, or was left there by another client's change.
        self.take_path(state, to);
        for spool in state.spools.values_mut() {
            if let Some(attempt) = &mut spool.attempt {
                attempt.moves.push((from.clone(), to.clone()));
            }
        }
        let moves = [(from.clone(), to.clone())];
        let moving = held_under(state, from);
        // An item inside a moved folder has both its id and its place moved, and is sent again once.
        let mut changed = BTreeSet::new();
        for (old_id, node) in moving {
            state.by_item.remove(&old_id);
            let new_id = moved_path(&moves, &old_id);
            if let Identity::Item { id, .. } = &mut state.nodes.get_mut(&node).unwrap().identity {
                *id = new_id.clone();
            }
            state.by_item.insert(new_id, node);
            changed.insert(node);
        }
        for (node, found) in &mut state.nodes {
            let place = match &mut found.identity {
                Identity::Item {
                    place: Some(place), ..
                }
                | Identity::New(place) => place,
                _ => continue,
            };
            if under(&place.folder, from).is_some() {
                place.folder = moved_path(&moves, &place.folder);
                changed.insert(*node);
            }
        }
        for (folder, children) in std::mem::take(&mut state.new_files) {
            let folder = moved_path(&moves, &folder);
            state.new_files.entry(folder).or_default().extend(children);
        }
        for node in changed {
            if let Bytes::Spooled(spool_id) = state.nodes[&node].bytes {
                upload::send_again(
                    state,
                    &self.uploads,
                    spool_id,
                    Instant::now() + self.options.settle,
                );
            }
        }
    }
}

impl Drop for Vfs {
    fn drop(&mut self) {
        if self.spool.is_none() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        // A spool file that sends nothing is deleted. One that still has to reach the remote stays on the disk.
        let local_only: Vec<SpoolId> = state
            .nodes
            .values()
            .filter_map(|node| match node.bytes {
                Bytes::Spooled(id) if self.sends(&state, id).is_none() => Some(id),
                _ => None,
            })
            .collect();
        for id in local_only {
            discard(&mut state, &self.room, id);
        }
    }
}

/// How a fetch ended when it did not fail.
enum Fetched {
    /// The node's bytes are the new spool file, with the edit in it.
    Published,

    /// Another fetch got there first, the node is gone, or a rename moved its path. The edit is not in the node's bytes yet.
    Replaced,
}

#[derive(Clone)]
enum Edit {
    /// Shared, so an edit that has to look at its node again does not copy its bytes.
    Write {
        offset: u64,
        data: Arc<Vec<u8>>,
    },
    SetLen(u64),
}

impl Edit {
    /// How long the file is at least once the edit is done.
    fn end(&self) -> u64 {
        match self {
            Edit::Write { offset, data } => offset.saturating_add(data.len() as u64),
            Edit::SetLen(size) => *size,
        }
    }
}

enum ReadSource {
    Spool { id: SpoolId, path: PathBuf },
    Remote(ItemId),
}

/// A first edit that fails or is cancelled leaves the file as the remote has it. The next read asks the provider.
struct FetchAttempt<'a> {
    vfs: &'a Vfs,
    node: NodeId,

    /// The spool file this attempt made, until it is published or discarded.
    spool: Option<SpoolId>,

    /// The fetch lock. A field is dropped after `drop` runs, so a writer waiting on the lock sees the node clean again, never mid-fetch.
    _held: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for FetchAttempt<'_> {
    fn drop(&mut self) {
        let mut state = self.vfs.state.lock().unwrap();
        // While the attempt lives, its node is fetching or gone: nothing else moves a node out of `Fetching`.
        if let Some(found) = state.nodes.get_mut(&self.node) {
            if matches!(found.bytes, Bytes::Fetching(_)) {
                found.bytes = Bytes::Clean;
            }
        }
        if let Some(id) = self.spool.take() {
            discard(&mut state, &self.vfs.room, id);
        }
    }
}

/// Settles a disk call: the spool file is `length` bytes long now, in place of its size and the room the call reserved. Its modified time moves even when the call failed, because a write that fails partway may still have changed bytes. The edit no longer holds the file, and when the node holds it the file waits out the settle time.
fn account(
    state: &Mutex<State>,
    room: &Notify,
    uploads: &Notify,
    settle: Duration,
    id: SpoolId,
    length: u64,
) {
    let mut state = state.lock().unwrap();
    let State {
        spools, spool_used, ..
    } = &mut *state;
    let Some(spool) = spools.get_mut(&id) else {
        return;
    };
    let charged = spool.size + spool.reserved;
    *spool_used = *spool_used - charged + length;
    if length < charged {
        room.notify_waiters();
    }
    spool.size = length;
    spool.reserved = 0;
    spool.modified = SystemTime::now();
    spool.editing = false;
    if upload::node_holds(&state, id) {
        upload::schedule(&mut state, uploads, id, Instant::now() + settle);
    }
    let _ = save_record(&mut state, id);
}

/// A spooled node's size and modified time, when it has a spool file.
fn spool_attributes(state: &State, node: NodeId) -> Option<Attributes> {
    let found = state.nodes.get(&node)?;
    let Bytes::Spooled(id) = &found.bytes else {
        return None;
    };
    let spool = state.spools.get(id)?;
    Some(Attributes {
        kind: Kind::File,
        size: spool.size,
        modified: spool.modified,
        revision: None,
        read_only: false,
    })
}

/// The name a new file shows under.
fn new_file_name(state: &State, rules: &NameRules, node: NodeId) -> String {
    let Identity::New(place) = &state.nodes[&node].identity else {
        unreachable!("only new files are listed as new files");
    };
    escape(&place.name, rules)
}

/// Each item of `listing` by id: its remote name, and its name in `shown`, which is `listing.remote` in the same order under the names the mount shows.
fn shown_names(listing: &Listing, shown: &[Item]) -> HashMap<ItemId, (String, String)> {
    listing
        .remote
        .iter()
        .zip(shown)
        .map(|(remote, shown)| (remote.id.clone(), (remote.name.clone(), shown.name.clone())))
        .collect()
}

/// The names, as the OS shows them, that the items of `remote` keep in `folder` (decision 0017). An item keeps the name `before` holds for it, from [`shown_names`] of the listing of `folder` the core holds: a program may have read that listing and act on its names one after another. Over that, an item whose node lives with its place in `folder` keeps the name the node records, which the OS may hold after the listing is gone. Each keeps a name only while the item's remote name is the one it was shown for: an item renamed since, by this mount or another client, takes a name afresh. It is read each time, because a lookup or a forget changes it while a listing stays cached.
fn last_shown(
    state: &State,
    rules: &NameRules,
    folder: &ItemId,
    remote: &[Item],
    before: &HashMap<ItemId, (String, String)>,
) -> HashMap<ItemId, String> {
    let mut names = HashMap::new();
    for item in remote {
        if let Some((remote_name, shown)) = before.get(&item.id) {
            if *remote_name == item.name {
                names.insert(item.id.clone(), shown.clone());
            }
        }
        let Some(node) = state.by_item.get(&item.id) else {
            continue;
        };
        let Identity::Item {
            place: Some(place), ..
        } = &state.nodes[node].identity
        else {
            continue;
        };
        if place.folder == *folder && place.remote.as_ref() == Some(&item.name) {
            names.insert(item.id.clone(), escape(&place.name, rules));
        }
    }
    names
}

/// The remote items of `folder` as the mount shows them when a new file holds a name one of them shows under: the new file keeps the name, and the remote item gets a suffix. `None` when no name collides, so `listing.shown` stands.
fn renamed_items(
    state: &State,
    rules: &NameRules,
    folder: &ItemId,
    listing: &Listing,
) -> Option<Vec<Item>> {
    let held = state.new_files.get(folder)?;
    // Walk the smaller side: a copy of many files into an empty folder must not check each new name against every earlier one.
    let collides = if held.len() <= listing.index.len() {
        held.keys().any(|key| listing.index.contains_key(key))
    } else {
        listing.index.keys().any(|key| held.contains_key(key))
    };
    if !collides {
        return None;
    }
    let names: Vec<String> = held
        .values()
        .map(|node| new_file_name(state, rules, *node))
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut remote = listing.remote.to_vec();
    // Only nodes hold names here. A new file never takes a name the OS was shown, so the names `listing.shown` gives the items it covers were never shown.
    unique_names(
        &mut remote,
        rules,
        &names,
        &listing.endings,
        &last_shown(state, rules, folder, &listing.remote, &HashMap::new()),
    );
    Some(remote)
}

/// The remote items of `folder` under the names the mount shows, with this mount's new files laid over them.
fn shown_items(
    state: &State,
    rules: &NameRules,
    folder: &ItemId,
    listing: &Listing,
) -> Arc<Vec<Item>> {
    renamed_items(state, rules, folder, listing)
        .map_or_else(|| Arc::clone(&listing.shown), Arc::new)
}

fn resolve(
    state: &State,
    rules: &NameRules,
    folder: &ItemId,
    listing: &Listing,
    name: &str,
) -> Option<Holder> {
    let wanted = (rules.key)(name);
    if let Some(node) = state
        .new_files
        .get(folder)
        .and_then(|held| held.get(&wanted))
    {
        return Some(Holder::New {
            node: *node,
            name: new_file_name(state, rules, *node),
        });
    }
    // `shown`, and the items `renamed_items` gives, are `listing.remote` in the same order under the names the mount shows.
    let found = match renamed_items(state, rules, folder, listing) {
        None => listing
            .index
            .get(&wanted)
            .map(|at| (*at, listing.shown[*at].name.clone())),
        Some(items) => items
            .into_iter()
            .enumerate()
            .find(|(_, item)| (rules.key)(&item.name) == wanted)
            .map(|(at, item)| (at, item.name)),
    };
    found.map(|(at, name)| Holder::Item {
        item: listing.remote[at].clone(),
        name,
    })
}

/// The frozen listing of `folder`, with one handle reference added to each entry node.
fn folder_entries(
    state: &mut State,
    rules: &NameRules,
    folder: &ItemId,
    listing: &Listing,
) -> Vec<Entry> {
    let items = shown_items(state, rules, folder, listing);
    let new_files: Vec<Holder> = state.new_files.get(folder).map_or(Vec::new(), |held| {
        held.values()
            .map(|node| Holder::New {
                node: *node,
                name: new_file_name(state, rules, *node),
            })
            .collect()
    });
    let mut entries = Vec::with_capacity(items.len() + new_files.len());
    // `items` is `listing.remote` in the same order, under the names the mount shows.
    let holders = items
        .iter()
        .zip(listing.remote.iter())
        .map(|(shown, item)| Holder::Item {
            item: item.clone(),
            name: shown.name.clone(),
        })
        .chain(new_files);
    for holder in holders {
        let entry = entry_for(state, rules, folder, listing, holder);
        state.nodes.get_mut(&entry.node).unwrap().handles += 1;
        entries.push(entry);
    }
    entries
}

/// The entry a holder shows as. An item gets its node, and the node keeps what the listing said about it and where it was shown. Counts nothing.
fn entry_for(
    state: &mut State,
    rules: &NameRules,
    folder: &ItemId,
    listing: &Listing,
    holder: Holder,
) -> Entry {
    match holder {
        Holder::New { node, name } => Entry {
            node,
            name,
            attributes: spool_attributes(state, node).unwrap(),
        },
        Holder::Item { item, name } => {
            let node = node_for(state, item.id);
            set_place(state, node, folder, unescape(&name, rules), item.name);
            let found = state.nodes.get_mut(&node).unwrap();
            let held = remember(&mut found.attributes, listing.asked, item.attributes);
            Entry {
                node,
                name,
                attributes: spool_attributes(state, node).unwrap_or(held),
            }
        }
    }
}

/// Notes where the mount shows an item: `name` is `unescape` of its shown name, and `remote` its remote name. A spooled item's record holds the place, so a new place is saved there too.
fn set_place(state: &mut State, node: NodeId, folder: &ItemId, name: String, remote: String) {
    let found = state.nodes.get_mut(&node).unwrap();
    let Identity::Item { place, .. } = &mut found.identity else {
        return;
    };
    let new = Place {
        folder: folder.clone(),
        name,
        remote: Some(remote),
    };
    if place.as_ref() == Some(&new) {
        return;
    }
    *place = Some(new);
    if let Bytes::Spooled(spool_id) = found.bytes {
        let _ = save_record(state, spool_id);
    }
}

/// What `id` holds after `path`, when `id` is `path` itself or inside it: `""`, or `/` and the rest. `path` is never the top of the mount, which no change can name.
fn under<'a>(id: &'a ItemId, path: &ItemId) -> Option<&'a str> {
    let rest = id.0.strip_prefix(path.0.as_str())?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

/// On a provider whose ids are paths, `path` and every path inside it may name other folders now. Drops the cached listings at and under it, and keeps a listing in flight from being kept ([`State::paths_changed`]).
fn forget_paths(state: &mut State, path: &ItemId) {
    state
        .listings
        .retain(|folder, _| under(folder, path).is_none());
    state.paths_changed = Some(Instant::now());
}

/// The nodes that hold `path` or a path inside it. `by_item` is ordered, so the paths inside are one range, and nothing else is read: an upload's confirm asks this for every file it makes.
fn held_under(state: &State, path: &ItemId) -> Vec<(ItemId, NodeId)> {
    let inside = format!("{}/", path.0);
    let exact = state.by_item.get_key_value(path);
    let below = state
        .by_item
        .range(ItemId(inside.clone())..)
        .take_while(|(id, _)| id.0.starts_with(&inside));
    exact
        .into_iter()
        .chain(below)
        .map(|(id, node)| (id.clone(), *node))
        .collect()
}

/// Applies each move in order. A path at or under `from` becomes `to` plus the same rest.
fn moved_path(moves: &[(ItemId, ItemId)], id: &ItemId) -> ItemId {
    let mut current = id.clone();
    for (from, to) in moves {
        if let Some(rest) = under(&current, from) {
            current = ItemId(format!("{}{rest}", to.0));
        }
    }
    current
}

/// The places of `folder` and of each folder above it, from the top of the mount down. Empty for the top. `None` when the core holds no node for a folder on the way.
fn places_above<'a>(state: &'a State, folder: &'a ItemId) -> Option<Vec<&'a Place>> {
    let mut places = Vec::new();
    let mut folder = folder;
    loop {
        let node = state.nodes.get(state.by_item.get(folder)?)?;
        match &node.identity {
            // Only the root has no place.
            Identity::Item { place: None, .. } => break,
            Identity::Item {
                place: Some(above), ..
            } => {
                places.push(above);
                folder = &above.folder;
            }
            _ => return None,
        }
    }
    places.reverse();
    Some(places)
}

/// Whether `node` still has the id a call asked the provider about. On a provider whose ids are paths, a rename can move the node, or retire it, while the call waits.
fn holds_id(state: &State, node: NodeId, id: &ItemId) -> bool {
    state
        .nodes
        .get(&node)
        .and_then(|found| found.identity.remote_id())
        == Some(id)
}

/// The folder's item id. A new file is not a folder. A node that is gone, or a removed item that kept no id, is [`VfsError::StaleHandle`].
fn folder_id(state: &State, node: NodeId) -> Result<ItemId, VfsError> {
    let Some(found) = state.nodes.get(&node) else {
        return Err(VfsError::StaleHandle);
    };
    match &found.identity {
        Identity::Item { id, .. } | Identity::Removed(Some(id)) => Ok(id.clone()),
        Identity::Removed(None) => Err(VfsError::StaleHandle),
        Identity::New(_) | Identity::Unnamed => Err(VfsError::NotAFolder),
    }
}

/// Gives a new file the name `name`, as the OS sent it, in `folder`.
fn list(state: &mut State, rules: &NameRules, node: NodeId, folder: &ItemId, name: &str) {
    let remote_name = unescape(name, rules);
    // The same key `unlist` takes it out by.
    let key = (rules.key)(&escape(&remote_name, rules));
    state.nodes.get_mut(&node).unwrap().identity = Identity::New(Place {
        folder: folder.clone(),
        name: remote_name,
        remote: None,
    });
    state
        .new_files
        .entry(folder.clone())
        .or_default()
        .insert(key, node);
}

/// Takes a new file out of its folder's new files. When a remote item in the cached listing shows under the file's name, the listing is dropped too (decision 0017, item 6).
fn unlist(state: &mut State, rules: &NameRules, node: NodeId) {
    let Identity::New(place) = &state.nodes[&node].identity else {
        return;
    };
    let folder = place.folder.clone();
    let key = (rules.key)(&escape(&place.name, rules));
    let held = state.new_files.get_mut(&folder).unwrap();
    held.remove(&key);
    if held.is_empty() {
        state.new_files.remove(&folder);
    }
    // A remote item may show under a mark because this file held its name, and the OS may hold it by that mark. The cached listing would show it under the name again, so it goes: the next one is built from the names the OS holds.
    if state
        .listings
        .get(&folder)
        .is_some_and(|listing| listing.index.contains_key(&key))
    {
        state.listings.remove(&folder);
    }
}

/// A new file loses its name, as a remove or a rename over it does. Its open handles still work, and its node goes once nothing holds it.
fn unname(state: &mut State, rules: &NameRules, room: &Notify, node: NodeId) {
    unlist(state, rules, node);
    state.nodes.get_mut(&node).unwrap().identity = Identity::Unnamed;
    if let Bytes::Spooled(spool_id) = state.nodes[&node].bytes {
        upload::stop_attempt(state, spool_id);
        let _ = save_record(state, spool_id);
    }
    drop_unreferenced(state, room, node);
}

fn discard(state: &mut State, room: &Notify, id: SpoolId) {
    let Some(spool) = state.spools.remove(&id) else {
        return;
    };
    state.spool_used -= spool.size + spool.reserved;
    state.queue.remove(&(spool.due, id));
    state.held.remove(&id);
    room.notify_waiters();
    // Unlinking is one quick call, and the sync callers (`release`, `forget`) cannot wait. When any caller returns, the bytes are gone. The record goes second: a crash between the two leaves a record with no file, which the next mount deletes.
    let _ = std::fs::remove_file(&spool.path);
    let _ = std::fs::remove_file(spool::record_path(&spool.path));
}

/// One item a copy makes, in the order it makes them: a folder before what it holds.
struct Planned {
    /// The item copied.
    id: ItemId,
    kind: Kind,
    /// The copy's remote name.
    name: String,
    /// Where in the plan the folder it goes in is. `None` for the copy's top item, which goes in `to`'s folder.
    folder: Option<usize>,
}

/// The nodes a walk of a path looked up. Dropping it gives each lookup back, on every way out.
struct Walked<'a> {
    vfs: &'a Vfs,
    nodes: Vec<NodeId>,
}

impl Drop for Walked<'_> {
    fn drop(&mut self) {
        for node in &self.nodes {
            self.vfs.forget(*node, 1);
        }
    }
}

/// A change the provider was asked to make. It ends one of two ways: `confirmed`, or dropped. Dropped (an error, the time limit, or a cancelled call), the remote may or may not have changed, so the cached listing of each folder it names is forgotten.
struct Unsettled<'a> {
    vfs: &'a Vfs,
    folders: Vec<ItemId>,
    settled: bool,
}

impl<'a> Unsettled<'a> {
    /// The provider confirmed the change. Stamps each folder and returns the state for the listing edits.
    fn confirmed(mut self) -> std::sync::MutexGuard<'a, State> {
        self.settled = true;
        let mut state = self.vfs.state.lock().unwrap();
        for folder in &self.folders {
            note_changed(&mut state, self.vfs.options.call_timeout, folder);
        }
        state
    }
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut state = self.vfs.state.lock().unwrap();
        for folder in &self.folders {
            note_changed(&mut state, self.vfs.options.call_timeout, folder);
            state.listings.remove(folder);
        }
    }
}

/// Stamps `State::changed` for `folder` and drops the stamps no listing in flight can be older than.
fn note_changed(state: &mut State, call_timeout: Duration, folder: &ItemId) {
    let now = Instant::now();
    state
        .changed
        .retain(|_, at| now.saturating_duration_since(*at) < call_timeout);
    state.changed.insert(folder.clone(), now);
}

fn node_for(state: &mut State, item: ItemId) -> NodeId {
    if let Some(id) = state.by_item.get(&item).copied() {
        return id;
    }
    let id = NodeId(state.next_node);
    state.next_node += 1;
    state.by_item.insert(item.clone(), id);
    state.nodes.insert(
        id,
        Node {
            identity: Identity::Item {
                id: item,
                place: None,
            },
            lookups: 0,
            handles: 0,
            writers: 0,
            attributes: None,
            may_add: None,
            bytes: Bytes::Clean,
        },
    );
    id
}

/// Stores an answer from the provider and returns the latest answer held. An answer asked for earlier never replaces one asked for later: a lookup can carry a listing that is older than the node's own answer, and a slow call can end after a later one.
fn remember<T: Clone>(held: &mut Option<(Asked, T)>, asked: Asked, answer: T) -> T {
    if held
        .as_ref()
        .is_some_and(|(kept, _)| (kept.generation, kept.at) > (asked.generation, asked.at))
    {
        return held.as_ref().unwrap().1.clone();
    }
    *held = Some((asked, answer.clone()));
    answer
}

/// Whether the item `id` has bytes the remote does not have: bytes in the spool, or a write fetching them to change them (decision 0009, choice 7). An item with no node has none.
fn has_unsent_bytes(state: &State, id: &ItemId) -> bool {
    state
        .by_item
        .get(id)
        .copied()
        .is_some_and(|node| !matches!(state.nodes[&node].bytes, Bytes::Clean))
}

/// Whether the provider's latest answer about this node marks it read-only. A file whose bytes are in the spool is not: the spool is the file. A node with no answer is not: the provider's own answer decides when the bytes reach it.
fn read_only(found: &Node) -> bool {
    !matches!(found.bytes, Bytes::Spooled(_))
        && found
            .attributes
            .as_ref()
            .is_some_and(|(_, attributes)| attributes.read_only)
}

/// The kind `node` holds, with no provider call. The root is a folder. A spooled node, and a new file, is a file. Anything else uses the kind its held attributes give, however old that answer is. `None` when the node holds no answer.
fn held_kind(node: NodeId, found: &Node) -> Option<Kind> {
    if node == Vfs::ROOT {
        return Some(Kind::Folder);
    }
    if matches!(found.bytes, Bytes::Spooled(_))
        || matches!(found.identity, Identity::New(_) | Identity::Unnamed)
    {
        return Some(Kind::File);
    }
    found
        .attributes
        .as_ref()
        .map(|(_, attributes)| attributes.kind)
}

/// Drops one handle reference on each node. A node nothing else holds goes away.
fn drop_handle_refs(state: &mut State, room: &Notify, nodes: impl IntoIterator<Item = NodeId>) {
    for node in nodes {
        if let Some(found) = state.nodes.get_mut(&node) {
            found.handles -= 1;
        }
        drop_unreferenced(state, room, node);
    }
}

fn drop_unreferenced(state: &mut State, room: &Notify, node: NodeId) {
    if node == Vfs::ROOT {
        return;
    }
    let Some(found) = state.nodes.get(&node) else {
        return;
    };
    if found.lookups != 0 || found.handles != 0 {
        return;
    }
    // A spooled item or new file is where its bytes go, so it stays after the OS forgets it.
    if matches!(found.bytes, Bytes::Spooled(_))
        && matches!(found.identity, Identity::Item { .. } | Identity::New(_))
    {
        return;
    }
    let found = state.nodes.remove(&node).unwrap();
    if let Some(id) = found.identity.remote_id() {
        if state.by_item.get(id) == Some(&node) {
            state.by_item.remove(id);
        }
    }
    if let Bytes::Spooled(id) = found.bytes {
        discard(state, room, id);
    }
}

fn insert_handle(state: &mut State, opened: Opened) -> HandleId {
    let handle = HandleId(state.next_handle);
    state.next_handle += 1;
    state.handles.insert(handle, opened);
    handle
}
