//! In-memory index of every file name on the local drives.
//!
//! On NTFS, when Quiver runs as administrator, the index is read straight from the
//! master file table, which takes seconds. Otherwise it falls back to a parallel
//! folder walk in the background.

use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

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

    /// Finds the index node for a folder path, if the folder is inside an indexed drive.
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
            let want = part.to_string_lossy().to_lowercase();
            cur = (0..self.nodes.len() as u32)
                .into_par_iter()
                .find_any(|&j| self.nodes[j as usize].parent == cur && self.lower(j) == want)?;
        }
        Some(cur)
    }

    /// Returns matching node ids (best matches first, capped at `limit`) and the total match count.
    pub fn search(
        &self,
        query: &str,
        within: Option<u32>,
        show_hidden: bool,
        show_system: bool,
        limit: usize,
    ) -> (Vec<u32>, usize) {
        let q = query.to_lowercase();
        let terms: Vec<&str> = q.split_whitespace().collect();
        if terms.is_empty() {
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
                let name = self.lower(i);
                terms.iter().all(|t| name.contains(t))
                    && within.map_or(true, |w| self.is_within(i, w))
            })
            .collect();
        let total = hits.len();
        if total <= 300_000 {
            let full = terms.join(" ");
            hits.par_sort_by_cached_key(|&i| {
                let name = self.lower(i);
                let rank = if name == full {
                    0
                } else if name.starts_with(terms[0]) {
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

pub struct IndexState {
    pub index: RwLock<Option<Arc<Index>>>,
    pub progress: AtomicUsize,
    pub building: AtomicBool,
    pub fast: AtomicBool,
}

impl IndexState {
    pub fn new() -> Arc<Self> {
        Arc::new(IndexState {
            index: RwLock::new(None),
            progress: AtomicUsize::new(0),
            building: AtomicBool::new(false),
            fast: AtomicBool::new(false),
        })
    }

    pub fn current(&self) -> Option<Arc<Index>> {
        self.index.read().ok().and_then(|g| g.clone())
    }
}

/// Builds a fresh index in the background; `done` runs when it is ready.
pub fn rebuild(state: Arc<IndexState>, done: impl FnOnce() + Send + 'static) {
    if state.building.swap(true, Ordering::SeqCst) {
        return;
    }
    state.progress.store(0, Ordering::Relaxed);
    std::thread::spawn(move || {
        let mut index = Index::default();
        let mut all_fast = true;
        for root in crate::shell::index_roots() {
            let r = index.add_root(root.clone());
            if crate::shell::mft_enumerate(&root, &mut index, r, &state.progress).is_err() {
                all_fast = false;
                walk_into(&mut index, &root, r, &state.progress);
            }
        }
        state.fast.store(all_fast, Ordering::Relaxed);
        if let Ok(mut g) = state.index.write() {
            *g = Some(Arc::new(index));
        }
        state.building.store(false, Ordering::SeqCst);
        done();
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
        let mut flags = 0;
        if is_dir {
            flags |= DIR;
        }
        if a.hidden {
            flags |= HIDDEN;
        }
        if a.system {
            flags |= SYSTEM;
        }
        if a.link {
            flags |= LINK;
        }
        items.push((name, flags, is_dir && !a.link));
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

        let (hits, total) = ix.search("budget", None, true, true, 10);
        assert_eq!(total, 3);
        assert_eq!(ix.name(hits[0]), "budget");
        assert_eq!(ix.search("budget", None, false, true, 10).1, 2);
        let within = ix.find(&base.join("Documents"));
        assert_eq!(within, Some(docs));
        assert_eq!(ix.search("budget", within, true, true, 10).1, 2);
        assert_eq!(ix.path(hits[0]), base.join("Documents").join("budget"));
    }

    #[test]
    #[ignore]
    fn bench_walk_and_search() {
        let root = PathBuf::from(std::env::var("QUIVER_BENCH_DIR").unwrap());
        let progress = AtomicUsize::new(0);
        let mut ix = Index::default();
        let r = ix.add_root(root.clone());
        let t = std::time::Instant::now();
        walk_into(&mut ix, &root, r, &progress);
        println!("walk: {} items in {:?}", ix.len(), t.elapsed());
        for q in ["file 12", "e", "nothing-matches-this"] {
            let t = std::time::Instant::now();
            let (_, n) = ix.search(q, None, true, true, SEARCH_LIMIT_TEST);
            println!("search {q:?}: {n} hits in {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        let n = crate::listing::read_folder(&root.join("d0")).unwrap().len();
        println!("list folder of {n}: {:?}", t.elapsed());
        println!(
            "index memory approx: {} MB",
            (ix.nodes.len() * std::mem::size_of::<Node>() + ix.names.len() + ix.lower.len())
                / 1_000_000
        );
    }
    const SEARCH_LIMIT_TEST: usize = 20_000;
}
