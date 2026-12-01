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

const FOLLOW_TIMEOUT: Duration = Duration::from_secs(30);

impl LiveSyncState {
    pub(super) fn commit_ended(&mut self) {
        self.awaiting_current = true;
        self.ask = true;
        self.stale_answers = self.answers_due;
    }
}

impl<S: Storage + Send + Sync + 'static> DriveView<S> {
    /// Switches every path with nothing Pending to a Head heard over Live Sync. Pass each
    /// [`Heard`] in the order it was said; if a fetch fails, nothing changes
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
                return Ok(());
            }
            let Some(target) = target else {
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

    /// Whether to ask the Durable Object what the Head is now. True once after each Commit ends,
    /// and after a follow failed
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

    /// Notes that a new Live Sync connection is opening, whose first message says the Head now.
    /// Asks made on earlier connections no longer count
    pub fn connecting(&self) {
        let mut state = lock(&self.state);
        state.live.answers_due = 1;
        state.live.stale_answers = 0;
    }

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

type Listing = BTreeMap<String, (Kind, Location)>;

#[derive(Default)]
struct Fetched {
    folders: HashMap<Location, Arc<Listing>>,
    files: HashMap<Location, Arc<FileNode>>,
}

enum Action {
    Remove {
        dir: NodeId,
        name: String,
        id: NodeId,
    },
    Add {
        dir: NodeId,
        name: String,
        kind: Kind,
        at: Location,
    },
    File {
        id: NodeId,
        at: Location,
        file: Option<Arc<FileNode>>,
    },
    Unloaded {
        id: NodeId,
        at: Location,
    },
    Dir {
        id: NodeId,
        at: Option<Location>,
        synced: Option<Location>,
        listed: bool,
        changed: bool,
    },
    Restore {
        dir: NodeId,
        name: String,
        tree: Restored,
    },
}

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

    fn dir(&mut self, id: NodeId, theirs: Option<Location>) -> Result<()> {
        self.merge_dir(id, None, theirs)
    }

    fn changed_dir(
        &mut self,
        id: NodeId,
        was: Option<Location>,
        theirs: Option<Location>,
    ) -> Result<()> {
        self.merge_dir(id, Some(was), theirs)
    }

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
            if let Some(at) = theirs {
                self.actions.push(Action::Unloaded { id, at });
            }
            return Ok(());
        };
        let unchanged_folder = node.dirty.is_none() && was.is_none();
        let synced = if unchanged_folder {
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
                    self.dir(child, now_dir)?;
                } else {
                    self.changed_dir(child, was_dir, now_dir)?;
                }
            } else if ours.is_none()
                && let (Some(was_at), Some(now_at)) = (was_dir, now_dir)
                && was_at != now_at
                && let Some(tree) = self.removed_dir(was_at, now_at)?
            {
                self.actions.push(Action::Restore {
                    dir: id,
                    name: name.clone(),
                    tree,
                });
                listed = true;
            }
        }
        self.actions.push(Action::Dir {
            id,
            at: if unchanged_folder { theirs } else { None },
            synced: theirs,
            listed,
            changed: was.is_some() && node.dirty.is_none(),
        });
        Ok(())
    }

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
                _ => {}
            }
        }
        Ok((!children.is_empty()).then_some(Restored::Folder {
            synced: now_at,
            children,
        }))
    }
}

enum Restored {
    Theirs(Kind, Location),
    Folder {
        synced: Location,
        children: Vec<(String, Restored)>,
    },
}

fn unchanged(ours: Option<&Node>, was: Option<(Kind, Location)>) -> bool {
    match (ours, was) {
        (None, None) => true,
        (Some(node), Some((kind, at))) => {
            node.dirty.is_none() && node_kind(node) == kind && node.at == Some(at)
        }
        _ => false,
    }
}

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

fn as_listed(state: &State, children: &BTreeMap<String, NodeId>) -> Listing {
    children
        .iter()
        .filter_map(|(name, &id)| {
            let node = state.node(id).ok()?;
            Some((name.clone(), (node_kind(node), node.at?)))
        })
        .collect()
}

fn listing(plain: &[u8], at: Location) -> Result<Listing> {
    FolderNode::decode(plain)?
        .entries
        .into_iter()
        .map(|entry| Ok((entry.name, (entry.kind, entry.node.resolve(at.tx_seq)?))))
        .collect()
}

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
