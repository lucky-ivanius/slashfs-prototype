//! Following the Heads that Live Sync reports (SPEC §5.6).
//!
//! When the view hears that the Drive's Head moved, it switches to the new Head for every
//! path it has nothing Pending for, and keeps its own version of every path it changed:
//!
//! - A path this view didn't change takes the new Head's version: a file shows the new
//!   content, a folder the new listing, and a path the new Head doesn't have goes.
//! - A path this view changed keeps this view's version, as the Commit that lands last
//!   would: an edited or new file, a removed or renamed one. Inside a folder this view
//!   changed, the other paths still follow. A folder this view removed comes back for what
//!   another writer added to it meanwhile, as the merge keeps it ([`crate::merge`]). Where
//!   both have a folder but this view's is another one, made anew or moved in, the two merge
//!   child by child, as the merge does.
//!
//! A path counts as unchanged when its node is not Pending and is the same node as the
//! folder's [`synced`](super::Node::synced) version lists under that name. Node numbers stay
//! the same for every path that is still there with the same kind, so a mount's open files
//! and folders keep working; a node that changed gets a new modification time, so a mount
//! client drops what it cached.
//!
//! Following never runs while a Commit does, and no Commit starts while it runs: the Commit
//! snapshots the tree, and lands nodes into it. Once a Commit ends, a move heard before it
//! landed may be older than the view's own Commit, so the view ignores moves until the
//! Durable Object says what the Head is now ([`DriveView::take_head_request`]). The
//! Durable Object sends each socket its messages in the order the Head moved, so every
//! message after that answer is newer. An answer to an ask made before the latest Commit
//! ended, or the first word of a connection opened before then, doesn't count
//! ([`DriveView::connecting`]).
//!
//! The tree is then the new Head with this view's changes on top, which is what its next
//! Commit is made from: the followed Head becomes the view's base, and a Commit from it
//! needs no merge unless the Head moves again.
//!
//! Every folder and file node the switch needs is fetched before anything changes, so a
//! follow that runs out of time changes nothing, and the view asks for the Head again.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use super::{
    Body, DriveView, FileState, Heard, LiveSyncState, Node, NodeId, NodeKind, ROOT, State,
};
use crate::engine::Head;
use crate::error::{Error, Result};
use crate::fetch::lock;
use crate::manifest::{FileNode, FolderNode, Kind, Location};
use crate::pending::{Base, Content};
use crate::storage::Storage;

/// The longest one follow may take, fetching the nodes it needs. Commits wait meanwhile.
const FOLLOW_TIMEOUT: Duration = Duration::from_secs(30);

impl LiveSyncState {
    /// Notes that a Commit ended: moves heard from now on are ignored until the Durable
    /// Object says what the Head is now, in answer to an ask made from now on.
    pub(super) fn commit_ended(&mut self) {
        self.awaiting_current = true;
        self.ask = true;
        self.stale_answers = self.answers_due;
    }
}

impl<S: Storage + Send + Sync + 'static> DriveView<S> {
    /// Takes a Head that the Drive's Durable Object reported over Live Sync, as the module
    /// docs of [`follow`](self) describe. Call it with each [`Heard`] in the order the
    /// Durable Object said them. A move heard while a Commit runs, or after one ended and
    /// before the Durable Object said what the Head is now, is ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Timeout`] or another fetch error if a node the switch needs could not
    /// be fetched. Nothing changes then, and [`take_head_request`](Self::take_head_request)
    /// asks for the Head again.
    pub fn follow(&self, heard: Heard) -> Result<()> {
        if let Heard::Generation { .. } | Heard::Removed = heard {
            return Ok(());
        }
        let _one = lock(&self.follow_lock);
        let target = {
            let mut state = lock(&self.state);
            let target = match heard {
                Heard::Moved(_) if state.live.awaiting_current => return Ok(()),
                Heard::Moved(head) => Some(head),
                Heard::Current(_) if state.live.stale_answers > 0 => {
                    // Asked for before the latest Commit ended, so maybe older than it.
                    state.live.stale_answers -= 1;
                    state.live.answers_due = state.live.answers_due.saturating_sub(1);
                    return Ok(());
                }
                Heard::Current(head) => {
                    state.live.answers_due = state.live.answers_due.saturating_sub(1);
                    state.live.awaiting_current = false;
                    head
                }
                Heard::Generation { .. } | Heard::Removed => return Ok(()),
            };
            if state.commit.in_flight {
                // Once the Commit lands, the view asks for the Head anyway.
                return Ok(());
            }
            let Some(target) = target else {
                // The Drive has no Head yet, so there is nothing to show but this view's own.
                return Ok(());
            };
            state.head = Some(target);
            if state.base == Some(target) {
                return Ok(());
            }
            state.live.following = true;
            target
        };
        let followed = self.switch_to(target);
        let mut state = lock(&self.state);
        state.live.following = false;
        if followed.is_err() {
            state.live.commit_ended();
        }
        drop(state);
        self.changed.notify_all();
        followed
    }

    /// Whether to ask the Drive's Durable Object what its Head is now, and answer with
    /// [`Heard::Current`]. True once after each Commit ends, and after a follow failed.
    #[must_use]
    pub fn take_head_request(&self) -> bool {
        let mut state = lock(&self.state);
        if state.live.ask && !state.commit.in_flight {
            state.live.ask = false;
            state.live.answers_due += 1;
            return true;
        }
        false
    }

    /// Notes that a new Live Sync connection is opening. Its first word says what the Head
    /// is now, as if the view had asked this moment, and nothing asked on an earlier
    /// connection will be answered.
    pub fn connecting(&self) {
        let mut state = lock(&self.state);
        state.live.answers_due = 1;
        state.live.stale_answers = 0;
    }

    /// Switches every unchanged path to `target`, fetching what that needs first.
    fn switch_to(&self, target: Head) -> Result<()> {
        let deadline = Instant::now() + FOLLOW_TIMEOUT;
        let mut fetched = Fetched::default();
        loop {
            let missing = {
                let mut state = lock(&self.state);
                let mut plan = Plan::new(&state, &fetched);
                plan.dir(ROOT, Some(target.root))?;
                if plan.missing.is_empty() {
                    let Plan { actions, .. } = plan;
                    let files = apply(&mut state, actions)?;
                    state.base = Some(target);
                    state.head = Some(target);
                    drop(state);
                    for (file, at) in files {
                        self.learn_chunks(&file, at)?;
                    }
                    return Ok(());
                }
                plan.missing
            };
            let wants: Vec<_> = missing
                .into_iter()
                .map(|(at, kind)| (at, kind, self.fetcher.manifest_node(at)))
                .collect();
            for (at, kind, want) in wants {
                let plain = want.wait(deadline, self.config.fetch_timeout)?;
                match kind {
                    Kind::Dir => {
                        fetched.folders.insert(at, Arc::new(listing(&plain, at)?));
                    }
                    Kind::File => {
                        fetched
                            .files
                            .insert(at, Arc::new(FileNode::decode(&plain)?));
                    }
                }
            }
        }
    }
}

/// A folder's children by name, with what each is and where its node lives.
type Listing = BTreeMap<String, (Kind, Location)>;

/// The folder and file nodes fetched for one follow, by location.
#[derive(Default)]
struct Fetched {
    folders: HashMap<Location, Arc<Listing>>,
    files: HashMap<Location, Arc<FileNode>>,
}

/// One change to the tree.
enum Action {
    /// Removes child `name`, node `id`, from folder `dir`, with everything under it.
    Remove {
        dir: NodeId,
        name: String,
        id: NodeId,
    },
    /// Adds child `name` to folder `dir`, not loaded yet.
    Add {
        dir: NodeId,
        name: String,
        kind: Kind,
        at: Location,
    },
    /// Points unchanged file `id` at the file node at `at`, holding `file` if it was loaded.
    File {
        id: NodeId,
        at: Location,
        file: Option<Arc<FileNode>>,
    },
    /// Points unchanged folder `id`, not loaded yet, at the folder node at `at`.
    Unloaded { id: NodeId, at: Location },
    /// Notes that loaded folder `id` now follows `synced`, and, if it is unchanged, that its
    /// node is `at`. `listed` says whether its children changed, and `changed` that the
    /// folder now counts as changed here.
    Dir {
        id: NodeId,
        at: Option<Location>,
        synced: Option<Location>,
        listed: bool,
        changed: bool,
    },
    /// Makes folder `name` in folder `dir` again, as a change of this view's own.
    Restore {
        dir: NodeId,
        name: String,
        tree: Restored,
    },
}

/// Works out the changes that switch the tree to a Head, from the nodes fetched so far.
/// Where a node is missing it notes the node and goes no deeper, and the follow fetches
/// what is missing and plans again.
struct Plan<'a> {
    state: &'a State,
    fetched: &'a Fetched,
    actions: Vec<Action>,
    missing: Vec<(Location, Kind)>,
}

impl<'a> Plan<'a> {
    fn new(state: &'a State, fetched: &'a Fetched) -> Self {
        Self {
            state,
            fetched,
            actions: Vec::new(),
            missing: Vec::new(),
        }
    }

    /// The listing of the folder node at `at`, or `None` (noted as missing) if it isn't
    /// fetched yet. No location is an empty folder.
    fn listing(&mut self, at: Option<Location>) -> Option<Arc<Listing>> {
        let Some(at) = at else {
            return Some(Arc::default());
        };
        let found = self.fetched.folders.get(&at).cloned();
        if found.is_none() {
            self.missing.push((at, Kind::Dir));
        }
        found
    }

    /// Plans the switch of folder `id` to `theirs`, the version of it in the new Head
    /// (`None` if the new Head has no folder there).
    fn dir(&mut self, id: NodeId, theirs: Option<Location>) -> Result<()> {
        self.merge_dir(id, None, theirs)
    }

    /// Plans the switch of folder `id` to `theirs`, as [`dir`](Self::dir) does, but
    /// comparing its children with `was`, the folder this path held in the Head last
    /// followed, rather than with the folder's own version. For a folder this view changed
    /// that isn't the one that was there, such as a new one or one moved in: the merge
    /// takes in what the other writer changed, child by child (ADR-0014).
    fn changed_dir(
        &mut self,
        id: NodeId,
        was: Option<Location>,
        theirs: Option<Location>,
    ) -> Result<()> {
        self.merge_dir(id, Some(was), theirs)
    }

    /// [`dir`](Self::dir) and [`changed_dir`](Self::changed_dir): `was` is `None` to compare
    /// with the folder's own version.
    fn merge_dir(
        &mut self,
        id: NodeId,
        was: Option<Option<Location>>,
        theirs: Option<Location>,
    ) -> Result<()> {
        let state = self.state;
        let node = state.node(id)?;
        let Body::Dir(children) = &node.body else {
            return Err(Error::Internal("Live Sync met a file where a folder was"));
        };
        let Some(children) = children else {
            // Not looked into yet, so nothing in it is Pending: it loads from `theirs`.
            if let Some(at) = theirs {
                self.actions.push(Action::Unloaded { id, at });
            }
            return Ok(());
        };
        let unchanged_folder = node.dirty.is_none() && was.is_none();
        let synced = if unchanged_folder {
            // An unchanged folder's children are exactly the version it was loaded from.
            Arc::new(as_listed(state, children))
        } else {
            match self.listing(was.unwrap_or(node.synced)) {
                Some(listing) => listing,
                None => return Ok(()),
            }
        };
        let Some(theirs_listing) = self.listing(theirs) else {
            return Ok(());
        };

        let names: BTreeSet<&String> = synced
            .keys()
            .chain(theirs_listing.keys())
            .chain(children.keys())
            .collect();
        let mut listed = false;
        for name in names {
            let ours = match children.get(name) {
                Some(&child) => Some((child, state.node(child)?)),
                None => None,
            };
            let was = synced.get(name).copied();
            let now = theirs_listing.get(name).copied();
            let was_dir = dir_at(was);
            let now_dir = dir_at(now);
            if unchanged(ours.map(|(_, node)| node), was) {
                listed |= self.take_theirs(id, name, ours, now)?;
            } else if let Some((child, node)) = ours
                && node.kind() == NodeKind::Dir
                && (was_dir.is_some() || now_dir.is_some())
            {
                if was_dir.is_some() && node.synced == was_dir {
                    // The same folder, changed here: what else changed in it still follows.
                    self.dir(child, now_dir)?;
                } else {
                    // Another folder in its place: it merges with what was and is there.
                    self.changed_dir(child, was_dir, now_dir)?;
                }
            } else if ours.is_none()
                && let (Some(was_at), Some(now_at)) = (was_dir, now_dir)
                && was_at != now_at
            {
                // Removed here, and changed by another writer: the folder stays for what
                // they added to it, as the merge keeps it (ADR-0014).
                if let Some(tree) = self.removed_dir(was_at, now_at)? {
                    self.actions.push(Action::Restore {
                        dir: id,
                        name: name.clone(),
                        tree,
                    });
                    listed = true;
                }
            }
        }
        self.actions.push(Action::Dir {
            id,
            at: if unchanged_folder { theirs } else { None },
            synced: theirs,
            listed,
            // A folder that wasn't changed here, merged with another: its node no longer
            // lists its children, so its next Commit writes it.
            changed: was.is_some() && node.dirty.is_none(),
        });
        Ok(())
    }

    /// Plans an unchanged path of folder `dir` taking `now`, its version in the new Head.
    /// Returns whether the folder's children change.
    fn take_theirs(
        &mut self,
        dir: NodeId,
        name: &str,
        ours: Option<(NodeId, &Node)>,
        now: Option<(Kind, Location)>,
    ) -> Result<bool> {
        let add = |kind, at| Action::Add {
            dir,
            name: name.to_string(),
            kind,
            at,
        };
        let remove = |id| Action::Remove {
            dir,
            name: name.to_string(),
            id,
        };
        Ok(match (ours, now) {
            (None, None) => false,
            (None, Some((kind, at))) => {
                self.actions.push(add(kind, at));
                true
            }
            (Some((id, _)), None) => {
                self.actions.push(remove(id));
                true
            }
            (Some((id, node)), Some((kind, at))) if node_kind(node) != kind => {
                self.actions.push(remove(id));
                self.actions.push(add(kind, at));
                true
            }
            (Some((_, node)), Some((_, at))) if node.at == Some(at) => false,
            (Some((id, node)), Some((Kind::File, at))) => {
                let file = match node.body {
                    Body::File(Some(_)) => match self.fetched.files.get(&at) {
                        Some(file) => Some(Arc::clone(file)),
                        None => {
                            self.missing.push((at, Kind::File));
                            return Ok(false);
                        }
                    },
                    _ => None,
                };
                self.actions.push(Action::File { id, at, file });
                false
            }
            (Some((id, _)), Some((Kind::Dir, at))) => {
                self.dir(id, Some(at))?;
                false
            }
        })
    }

    /// What stays of a folder this view removed, which was `was_at` and is `now_at` in the
    /// new Head: whatever another writer added to it, and the folders in it they changed,
    /// for what they added to those. `None` if nothing stays, or a node is still missing.
    fn removed_dir(&mut self, was_at: Location, now_at: Location) -> Result<Option<Restored>> {
        let (was, now) = (self.listing(Some(was_at)), self.listing(Some(now_at)));
        let (Some(was), Some(now)) = (was, now) else {
            return Ok(None);
        };
        let mut children = Vec::new();
        for (name, &(kind, at)) in now.iter() {
            match (was.get(name), kind) {
                (None, _) => children.push((name.clone(), Restored::Theirs(kind, at))),
                (Some(&(Kind::Dir, was_at)), Kind::Dir) if was_at != at => {
                    if let Some(tree) = self.removed_dir(was_at, at)? {
                        children.push((name.clone(), tree));
                    }
                }
                // Removed here and unchanged there, or changed on both sides: the removal
                // lands last.
                _ => {}
            }
        }
        Ok((!children.is_empty()).then_some(Restored::Folder {
            synced: now_at,
            children,
        }))
    }
}

/// A folder this view removed that comes back for what another writer added to it.
enum Restored {
    /// A file or folder as the new Head has it.
    Theirs(Kind, Location),
    /// A folder of this view's own, made again, which `synced` is the new Head's version of.
    Folder {
        synced: Location,
        children: Vec<(String, Restored)>,
    },
}

/// Whether a path is as the folder's synced version has it: `ours` is the node there now,
/// `was` the synced version's child of that name.
fn unchanged(ours: Option<&Node>, was: Option<(Kind, Location)>) -> bool {
    match (ours, was) {
        (None, None) => true,
        (Some(node), Some((kind, at))) => {
            node.dirty.is_none() && node_kind(node) == kind && node.at == Some(at)
        }
        _ => false,
    }
}

/// Where the folder `child` is, if it is a folder.
fn dir_at(child: Option<(Kind, Location)>) -> Option<Location> {
    match child {
        Some((Kind::Dir, at)) => Some(at),
        _ => None,
    }
}

fn node_kind(node: &Node) -> Kind {
    match node.kind() {
        NodeKind::Dir => Kind::Dir,
        NodeKind::File => Kind::File,
    }
}

/// An unchanged folder's children as its node lists them.
fn as_listed(state: &State, children: &BTreeMap<String, NodeId>) -> Listing {
    children
        .iter()
        .filter_map(|(name, &id)| {
            let node = state.node(id).ok()?;
            Some((name.clone(), (node_kind(node), node.at?)))
        })
        .collect()
}

/// The children of the folder node `plain`, read from `at`.
fn listing(plain: &[u8], at: Location) -> Result<Listing> {
    FolderNode::decode(plain)?
        .entries
        .into_iter()
        .map(|entry| Ok((entry.name, (entry.kind, entry.node.resolve(at.tx_seq)?))))
        .collect()
}

/// Makes the planned changes. Returns the file nodes it put in, for dedup.
fn apply(state: &mut State, actions: Vec<Action>) -> Result<Vec<(Arc<FileNode>, Location)>> {
    let now = SystemTime::now();
    let mut files = Vec::new();
    for action in actions {
        match action {
            Action::Remove { dir, name, id } => {
                state.children_mut(dir)?.remove(&name);
                remove_tree(state, id);
            }
            Action::Add {
                dir,
                name,
                kind,
                at,
            } => add(state, dir, name, kind, at, now)?,
            Action::File { id, at, file } => {
                let node = state.node_mut(id)?;
                node.at = Some(at);
                node.mtime = now;
                node.read_end = None;
                node.body = Body::File(file.map(|file| {
                    files.push((Arc::clone(&file), at));
                    FileState {
                        content: Content::committed(Base {
                            node: file,
                            holder: at.tx_seq,
                        }),
                        cut_since_snapshot: None,
                    }
                }));
            }
            Action::Unloaded { id, at } => {
                let node = state.node_mut(id)?;
                node.at = Some(at);
                node.synced = Some(at);
                node.mtime = now;
            }
            Action::Dir {
                id,
                at,
                synced,
                listed,
                changed,
            } => {
                let node = state.node_mut(id)?;
                if let Some(at) = at {
                    node.at = Some(at);
                }
                node.synced = synced;
                if listed {
                    node.mtime = now;
                }
                if changed {
                    let generation = state.next_gen();
                    state.touch(id, generation);
                }
            }
            Action::Restore { dir, name, tree } => restore(state, dir, name, tree, now)?,
        }
    }
    Ok(files)
}

/// Adds child `name` to folder `dir`, not loaded yet, as the node at `at` has it.
fn add(
    state: &mut State,
    dir: NodeId,
    name: String,
    kind: Kind,
    at: Location,
    now: SystemTime,
) -> Result<()> {
    let id = state.push(Node::unloaded(dir, name.clone(), kind, at, now));
    state.children_mut(dir)?.insert(name, id);
    Ok(())
}

/// Makes `tree` child `name` of folder `dir`. A folder of this view's own is a change it
/// Commits, like any other.
fn restore(
    state: &mut State,
    dir: NodeId,
    name: String,
    tree: Restored,
    now: SystemTime,
) -> Result<()> {
    match tree {
        Restored::Theirs(kind, at) => add(state, dir, name, kind, at, now),
        Restored::Folder { synced, children } => {
            let mut node = Node::new(dir, name.clone(), now, Body::Dir(Some(BTreeMap::new())));
            node.synced = Some(synced);
            let id = state.push(node);
            state.children_mut(dir)?.insert(name, id);
            for (name, child) in children {
                restore(state, id, name, child, now)?;
            }
            let generation = state.next_gen();
            state.touch(id, generation);
            Ok(())
        }
    }
}

/// Removes node `id` and everything under it. None of it is Pending.
fn remove_tree(state: &mut State, id: NodeId) {
    let below: Vec<NodeId> = match state.node(id).map(|node| &node.body) {
        Ok(Body::Dir(Some(children))) => children.values().copied().collect(),
        _ => Vec::new(),
    };
    for child in below {
        remove_tree(state, child);
    }
    state.remove_node(id);
}
