//! In-memory index of every file name on the local drives.
//!
//! On NTFS, when Quiver runs as administrator, the index is read straight from the
//! master file table, which takes seconds. Otherwise it falls back to a parallel
//! folder walk in the background. Once built, a recursive watcher keeps it current.

use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::listing::Query;

pub const DIR: u8 = 1;
pub const HIDDEN: u8 = 2;
pub const SYSTEM: u8 = 4;
pub const LINK: u8 = 8;
pub const ROOT: u8 = 16;
pub const SKIP: u8 = 32;

const NONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Node {
    parent: u32,
    name_off: u32,
    lower_off: u32,
    name_len: u16,
    lower_len: u16,
    flags: u8,
}

#[derive(Default)]
pub struct Index {
    nodes: Vec<Node>,
    names: String,
    lower: String,
    roots: HashMap<u32, PathBuf>,
    /// (parent, lowercase name) hash -> node, for fast path lookups.
    lookup: HashMap<u64, u32>,
}

fn key(parent: u32, lower: &str) -> u64 {
    // FNV-1a: cheap and good enough for a verified lookup.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in parent.to_le_bytes().iter().chain(lower.as_bytes()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

impl Index {
    pub fn len(&self) -> usize {
        self.nodes.len() - self.roots.len()
    }

    pub(crate) fn push(&mut self, parent: u32, name: &str, flags: u8) -> u32 {
        // Most names are ASCII: lowercase without allocating.
        let owned;
        let lower: &str = if name.is_ascii() && !name.bytes().any(|b| b.is_ascii_uppercase()) {
            name
        } else {
            owned = name.to_lowercase();
            &owned
        };
        let node = Node {
            parent,
            name_off: self.names.len() as u32,
            name_len: name.len().min(u16::MAX as usize) as u16,
            lower_off: self.lower.len() as u32,
            lower_len: lower.len().min(u16::MAX as usize) as u16,
            flags,
        };
        self.names.push_str(name);
        self.lower.push_str(lower);
        self.nodes.push(node);
        (self.nodes.len() - 1) as u32
    }

    pub(crate) fn set_parent(&mut self, i: u32, parent: u32) {
        self.nodes[i as usize].parent = parent;
    }

    pub(crate) fn mark_skip(&mut self, i: u32) {
        self.nodes[i as usize].flags |= SKIP;
    }

    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }

    fn add_root(&mut self, path: PathBuf) -> u32 {
        let name = path.display().to_string();
        let i = self.push(NONE, &name, ROOT | DIR);
        self.roots.insert(i, path);
        i
    }

    /// Builds the path lookup once every parent is known.
    fn finish(&mut self) {
        let mut lookup = HashMap::with_capacity(self.nodes.len());
        for i in 0..self.nodes.len() as u32 {
            let n = self.nodes[i as usize];
            if n.flags & (SKIP | ROOT) == 0 {
                lookup.insert(key(n.parent, self.lower(i)), i);
            }
        }
        self.lookup = lookup;
    }

    pub fn name(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..(n.name_off + n.name_len as u32) as usize]
    }

    fn lower(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.lower[n.lower_off as usize..(n.lower_off + n.lower_len as u32) as usize]
    }

    pub fn flags(&self, i: u32) -> u8 {
        self.nodes[i as usize].flags
    }

    pub fn path(&self, i: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = i;
        for _ in 0..512 {
            if let Some(root) = self.roots.get(&cur) {
                let mut p = root.clone();
                for part in parts.iter().rev() {
                    p.push(part);
                }
                return p;
            }
            parts.push(self.name(cur));
            cur = self.nodes[cur as usize].parent;
            if cur == NONE {
                break;
            }
        }
        PathBuf::from(self.name(i))
    }

    fn is_within(&self, mut i: u32, ancestor: u32) -> bool {
        for _ in 0..512 {
            let p = self.nodes[i as usize].parent;
            if p == ancestor {
                return true;
            }
            if p == NONE {
                return false;
            }
            i = p;
        }
        false
    }

    fn child(&self, parent: u32, lower: &str) -> Option<u32> {
        let i = *self.lookup.get(&key(parent, lower))?;
        let n = self.nodes[i as usize];
        (n.parent == parent && n.flags & SKIP == 0 && self.lower(i) == lower).then_some(i)
    }

    /// Finds the index node for a path, if it is inside an indexed drive.
    pub fn find(&self, path: &Path) -> Option<u32> {
        let (root, root_path) = self
            .roots
            .iter()
            .filter(|(_, rp)| path.starts_with(rp))
            .max_by_key(|(_, rp)| rp.as_os_str().len())?;
        let rest = path.strip_prefix(root_path).ok()?;
        let mut cur = *root;
        for comp in rest.components() {
            let Component::Normal(part) = comp else {
                continue;
            };
            cur = self.child(cur, &part.to_string_lossy().to_lowercase())?;
        }
        Some(cur)
    }

    /// Adds a file or folder that appeared on disk. Folders are walked so moved-in trees show up.
    fn add_path(&mut self, path: &Path) {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let Some(pid) = self.find(parent) else { return };
        let name = name.to_string_lossy().into_owned();
        if self.child(pid, &name.to_lowercase()).is_some() {
            return;
        }
        let Ok(md) = std::fs::symlink_metadata(path) else {
            return;
        };
        let (a, is_dir) = crate::listing::attrs_of(path, &name, &md);
        let id = self.add_child(pid, &name, flags_of(is_dir, &a));
        if is_dir && !a.link {
            let mut stack = vec![(id, path.to_path_buf())];
            while let Some((dir_id, dir)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for de in rd.flatten() {
                    let Ok(md) = de.metadata() else { continue };
                    let n = de.file_name().to_string_lossy().into_owned();
                    let (a, d) = crate::listing::attrs_of(&de.path(), &n, &md);
                    let cid = self.add_child(dir_id, &n, flags_of(d, &a));
                    if d && !a.link {
                        stack.push((cid, de.path()));
                    }
                }
            }
        }
    }

    fn add_child(&mut self, parent: u32, name: &str, flags: u8) -> u32 {
        let i = self.push(parent, name, flags);
        let k = key(parent, self.lower(i));
        self.lookup.insert(k, i);
        i
    }

    /// Marks a removed item. Returns it when it was a folder, so its contents can be
    /// dropped in one pass per batch rather than one full scan per folder.
    fn remove_path(&mut self, path: &Path) -> Option<u32> {
        let id = self.find(path)?;
        if self.flags(id) & ROOT != 0 {
            return None;
        }
        self.mark_skip(id);
        self.lookup
            .remove(&key(self.nodes[id as usize].parent, self.lower(id)));
        (self.flags(id) & DIR != 0).then_some(id)
    }

    /// Hides everything inside the given removed folders.
    fn drop_inside(&mut self, dirs: &std::collections::HashSet<u32>) {
        if dirs.is_empty() {
            return;
        }
        let inside: Vec<u32> = (0..self.nodes.len() as u32)
            .into_par_iter()
            .filter(|&j| {
                if self.nodes[j as usize].flags & SKIP != 0 {
                    return false;
                }
                let mut p = self.nodes[j as usize].parent;
                for _ in 0..512 {
                    if p == NONE {
                        return false;
                    }
                    if dirs.contains(&p) {
                        return true;
                    }
                    p = self.nodes[p as usize].parent;
                }
                false
            })
            .collect();
        for j in inside {
            self.mark_skip(j);
            let n = self.nodes[j as usize];
            self.lookup.remove(&key(n.parent, self.lower(j)));
        }
    }

    /// Returns matching node ids (best matches first, capped at `limit`) and the total match count.
    pub fn search(
        &self,
        q: &Query,
        within: Option<u32>,
        show_hidden: bool,
        show_system: bool,
        limit: usize,
    ) -> (Vec<u32>, usize) {
        if q.is_empty() {
            return (Vec::new(), 0);
        }
        let mut hits: Vec<u32> = (0..self.nodes.len() as u32)
            .into_par_iter()
            .filter(|&i| {
                let f = self.nodes[i as usize].flags;
                if f & (ROOT | SKIP) != 0
                    || (!show_hidden && f & HIDDEN != 0 && f & SYSTEM == 0)
                    || (!show_system && f & HIDDEN != 0 && f & SYSTEM != 0)
                {
                    return false;
                }
                q.matches(self.lower(i), f & DIR != 0)
                    && within.is_none_or(|w| self.is_within(i, w))
            })
            .collect();
        let total = hits.len();
        if total <= 300_000 {
            let full = q.terms.join(" ");
            let first = q.terms.first().map(String::as_str).unwrap_or("");
            hits.par_sort_by_cached_key(|&i| {
                let name = self.lower(i);
                let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
                let rank = if !full.is_empty() && (name == full || stem == full) {
                    0
                } else if name.starts_with(first) {
                    1
                } else {
                    2
                };
                (rank, name.len(), name)
            });
        }
        hits.truncate(limit);
        (hits, total)
    }
}

fn flags_of(is_dir: bool, a: &crate::listing::Attrs) -> u8 {
    let mut f = 0;
    if is_dir {
        f |= DIR;
    }
    if a.hidden {
        f |= HIDDEN;
    }
    if a.system {
        f |= SYSTEM;
    }
    if a.link {
        f |= LINK;
    }
    f
}

pub struct IndexState {
    pub index: RwLock<Option<Index>>,
    pub progress: AtomicUsize,
    /// Mirrors of the index state the UI reads every frame, so it never waits on the lock.
    is_ready: AtomicBool,
    count: AtomicUsize,
    pub building: AtomicBool,
    pub fast: AtomicBool,
    live: AtomicBool,
    last_build: Mutex<Option<Instant>>,
}

impl IndexState {
    pub fn new() -> Arc<Self> {
        Arc::new(IndexState {
            index: RwLock::new(None),
            progress: AtomicUsize::new(0),
            is_ready: AtomicBool::new(false),
            count: AtomicUsize::new(0),
            building: AtomicBool::new(false),
            fast: AtomicBool::new(false),
            live: AtomicBool::new(false),
            last_build: Mutex::new(None),
        })
    }

    pub fn ready(&self) -> bool {
        self.is_ready.load(Ordering::Relaxed)
    }

    pub fn len(&self) -> Option<usize> {
        self.ready().then(|| self.count.load(Ordering::Relaxed))
    }
}

/// Builds a fresh index in the background; `done` runs when it is ready.
pub fn rebuild(state: Arc<IndexState>, done: impl Fn() + Send + Sync + 'static) {
    if state.building.swap(true, Ordering::SeqCst) {
        return;
    }
    state.progress.store(0, Ordering::Relaxed);
    let done: Arc<dyn Fn() + Send + Sync> = Arc::new(done);
    std::thread::spawn(move || {
        let mut index = Index::default();
        let mut all_fast = true;
        let roots = crate::shell::index_roots();
        for root in &roots {
            let r = index.add_root(root.clone());
            if crate::shell::mft_enumerate(root, &mut index, r, &state.progress).is_err() {
                all_fast = false;
                walk_into(&mut index, root, r, &state.progress);
            }
        }
        index.finish();
        state.fast.store(all_fast, Ordering::Relaxed);
        state.count.store(index.len(), Ordering::Relaxed);
        if let Ok(mut g) = state.index.write() {
            *g = Some(index);
        }
        state.is_ready.store(true, Ordering::Relaxed);
        if let Ok(mut t) = state.last_build.lock() {
            *t = Some(Instant::now());
        }
        state.building.store(false, Ordering::SeqCst);
        if !state.live.swap(true, Ordering::SeqCst) {
            watch(state.clone(), roots, done.clone());
        }
        done();
    });
}

/// Applies file system changes to the index as they happen.
fn watch(state: Arc<IndexState>, roots: Vec<PathBuf>, done: Arc<dyn Fn() + Send + Sync>) {
    use notify::event::{EventKind, ModifyKind, RenameMode};
    use notify::Watcher;
    let (tx, rx) = std::sync::mpsc::channel::<notify::Event>();
    let Ok(mut watcher) = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        if let Ok(ev) = ev {
            let _ = tx.send(ev);
        }
    }) else {
        return;
    };
    for r in &roots {
        let _ = watcher.watch(r, notify::RecursiveMode::Recursive);
    }
    std::thread::spawn(move || {
        let _keep = watcher;
        loop {
            let Ok(first) = rx.recv() else { return };
            // Gather a burst of changes and apply them under one write lock.
            let mut batch = vec![first];
            let until = Instant::now() + Duration::from_millis(400);
            while let Ok(ev) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                batch.push(ev);
            }
            let mut rescan = false;
            if let Ok(mut g) = state.index.write() {
                let Some(ix) = g.as_mut() else { continue };
                let mut removed = std::collections::HashSet::new();
                for ev in batch {
                    if ev.need_rescan() {
                        rescan = true;
                        continue;
                    }
                    match ev.kind {
                        EventKind::Create(_)
                        | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                            ev.paths.iter().for_each(|p| ix.add_path(p));
                        }
                        EventKind::Remove(_)
                        | EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                            removed.extend(ev.paths.iter().filter_map(|p| ix.remove_path(p)));
                        }
                        EventKind::Modify(ModifyKind::Name(RenameMode::Both))
                            if ev.paths.len() == 2 =>
                        {
                            removed.extend(ix.remove_path(&ev.paths[0]));
                            ix.add_path(&ev.paths[1]);
                        }
                        EventKind::Modify(ModifyKind::Name(_)) => {
                            for p in &ev.paths {
                                if p.exists() {
                                    ix.add_path(p);
                                } else {
                                    removed.extend(ix.remove_path(p));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                ix.drop_inside(&removed);
                let live = ix
                    .nodes
                    .iter()
                    .filter(|n| n.flags & (SKIP | ROOT) == 0)
                    .count();
                state.count.store(live, Ordering::Relaxed);
            }
            // The watcher dropped events (heavy disk activity): rebuild, at most every 10 minutes.
            let stale = state
                .last_build
                .lock()
                .ok()
                .and_then(|t| *t)
                .is_none_or(|t| t.elapsed() > Duration::from_secs(600));
            if rescan && stale {
                let d = done.clone();
                rebuild(state.clone(), move || d());
            }
        }
    });
}

fn walk_into(index: &mut Index, root: &Path, root_idx: u32, progress: &AtomicUsize) {
    let shared = Mutex::new(std::mem::take(index));
    rayon::scope(|s| walk_dir(s, root.to_path_buf(), root_idx, &shared, progress));
    *index = shared.into_inner().unwrap_or_default();
}

fn walk_dir<'s>(
    s: &rayon::Scope<'s>,
    dir: PathBuf,
    idx: u32,
    shared: &'s Mutex<Index>,
    progress: &'s AtomicUsize,
) {
    if crate::shell::skip_when_walking(&dir) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut items = Vec::new();
    for de in rd.flatten() {
        let Ok(md) = de.metadata() else { continue };
        let name = de.file_name().to_string_lossy().into_owned();
        let (a, is_dir) = crate::listing::attrs_of(&de.path(), &name, &md);
        items.push((name, flags_of(is_dir, &a), is_dir && !a.link));
    }
    progress.fetch_add(items.len(), Ordering::Relaxed);
    let mut subdirs = Vec::new();
    if let Ok(mut g) = shared.lock() {
        for (name, flags, recurse) in items {
            let i = g.push(idx, &name, flags);
            if recurse {
                subdirs.push((i, dir.join(name)));
            }
        }
    }
    for (i, path) in subdirs {
        s.spawn(move |s| walk_dir(s, path, i, shared, progress));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listing::Kind;

    #[test]
    fn search_ranks_and_scopes() {
        let mut ix = Index::default();
        let base = std::env::temp_dir();
        let root = ix.add_root(base.clone());
        let docs = ix.push(root, "Documents", DIR);
        ix.push(docs, "Budget 2026.xlsx", 0);
        ix.push(docs, "budget", 0);
        let other = ix.push(root, "Other", DIR);
        ix.push(other, "old budget.txt", HIDDEN);
        ix.finish();

        let q = Query::parse("budget", Kind::Any);
        let (hits, total) = ix.search(&q, None, true, true, 10);
        assert_eq!(total, 3);
        assert_eq!(ix.name(hits[0]), "budget");
        assert_eq!(ix.search(&q, None, false, true, 10).1, 2);
        let within = ix.find(&base.join("Documents"));
        assert_eq!(within, Some(docs));
        assert_eq!(ix.search(&q, within, true, true, 10).1, 2);
        assert_eq!(ix.path(hits[0]), base.join("Documents").join("budget"));
        assert_eq!(
            ix.search(&Query::parse("ext:xlsx", Kind::Any), None, true, true, 10)
                .1,
            1
        );

        let gone = ix
            .remove_path(&base.join("Documents"))
            .into_iter()
            .collect();
        ix.drop_inside(&gone);
        assert_eq!(ix.search(&q, None, true, true, 10).1, 1);
    }

    #[test]
    #[ignore]
    fn bench_walk_and_search() {
        let root = PathBuf::from(std::env::var("QUIVER_BENCH_DIR").unwrap());
        let progress = AtomicUsize::new(0);
        let mut ix = Index::default();
        let r = ix.add_root(root.clone());
        let t = Instant::now();
        walk_into(&mut ix, &root, r, &progress);
        ix.finish();
        println!("walk: {} items in {:?}", ix.len(), t.elapsed());
        for q in ["file 12", "e", "nothing-matches-this", "ext:txt"] {
            let t = Instant::now();
            let (_, n) = ix.search(&Query::parse(q, Kind::Any), None, true, true, 20_000);
            println!("search {q:?}: {n} hits in {:?}", t.elapsed());
        }
        let t = Instant::now();
        let found = ix.find(&root.join("d150").join("Some File_150_999.txt"));
        println!("find: {:?} in {:?}", found.is_some(), t.elapsed());
    }
}
