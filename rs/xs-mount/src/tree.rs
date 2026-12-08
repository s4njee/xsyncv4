//! The served tree as Windows sees it, built from one WALK: every lookup, listing and
//! attribute query is answered here, without a round trip.
//!
//! Each directory's children are kept sorted by their case-folded Windows name, which is
//! the order directory listings use, and are unique under that key: of names that differ
//! only by case (or map to the same Windows name), the first in byte order keeps it and
//! the others get `~2`, `~3`... before their extension.

use std::collections::HashMap;

use xs_fs::proto::join;
use xs_fs::{Attrs, Entry, Kind};

use crate::names::{display, fold, to_windows, was_mapped, with_suffix, WinName};

pub type NodeId = usize;
pub const ROOT: NodeId = 0;

#[derive(Debug, Clone)]
pub struct Node {
    /// The Windows name; empty for the root.
    pub name: WinName,
    /// `fold(name)`, the key lookups and listings use.
    pub key: WinName,
    /// The path the server knows it by.
    pub server_path: Vec<u8>,
    pub attrs: Attrs,
    pub parent: NodeId,
    /// Sorted by `key`.
    children: Vec<NodeId>,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.attrs.kind == Kind::Dir
    }
}

/// Why a name on Windows differs from the server's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rename {
    /// Characters Windows does not allow were mapped (see `names`).
    Mapped,
    /// Another name in the same directory differs only by case.
    CaseCollision,
}

/// The result of looking up a Windows path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lookup {
    Found(NodeId),
    /// The parent exists but has no such entry.
    NotFound,
    /// A component before the last is missing or not a directory.
    PathNotFound,
}

#[derive(Debug)]
pub struct Tree {
    nodes: Vec<Node>,
    renamed: Vec<(NodeId, Rename)>,
}

impl Tree {
    /// A tree from the root's attributes and a WALK of it. Entries must come parents first,
    /// as WALK sends them; devices and other special files are left out, since Windows
    /// cannot open them.
    pub fn from_walk(root: Attrs, entries: impl IntoIterator<Item = Entry>) -> Tree {
        let root =
            Node { name: Vec::new(), key: Vec::new(), server_path: Vec::new(), attrs: root, parent: ROOT, children: Vec::new() };
        let mut tree = Tree { nodes: vec![root], renamed: Vec::new() };
        let mut by_path: HashMap<Vec<u8>, NodeId> = HashMap::from([(Vec::new(), ROOT)]);
        // Per directory, the keys taken so far.
        let mut taken: HashMap<NodeId, HashMap<WinName, NodeId>> = HashMap::new();
        for entry in entries {
            if entry.attrs.kind == Kind::Other {
                continue;
            }
            let (parent_path, name) = match entry.name.iter().rposition(|&b| b == b'/') {
                Some(at) => (&entry.name[..at], &entry.name[at + 1..]),
                None => (&[][..], &entry.name[..]),
            };
            let Some(&parent) = by_path.get(parent_path) else { continue };
            if !tree.nodes[parent].is_dir() {
                continue;
            }
            let mapped = to_windows(name);
            let mut rename = was_mapped(name, &mapped).then_some(Rename::Mapped);
            let keys = taken.entry(parent).or_default();
            let mut windows = mapped.clone();
            let mut n = 1;
            while keys.contains_key(&fold(&windows)) {
                n += 1;
                windows = with_suffix(&mapped, n);
                rename = Some(Rename::CaseCollision);
            }
            let id = tree.nodes.len();
            let key = fold(&windows);
            keys.insert(key.clone(), id);
            tree.nodes.push(Node {
                name: windows,
                key,
                server_path: join(parent_path, name),
                attrs: entry.attrs,
                parent,
                children: Vec::new(),
            });
            tree.nodes[parent].children.push(id);
            if tree.nodes[id].is_dir() {
                by_path.insert(entry.name, id);
            }
            if let Some(rename) = rename {
                tree.renamed.push((id, rename));
            }
        }
        let keys: Vec<WinName> = tree.nodes.iter().map(|node| node.key.clone()).collect();
        for node in &mut tree.nodes {
            node.children.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        }
        tree
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id]
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    /// The child of `dir` whose name matches `name` regardless of case.
    pub fn child(&self, dir: NodeId, name: &[u16]) -> Option<NodeId> {
        let key = fold(name);
        let children = &self.nodes[dir].children;
        children.binary_search_by(|&id| self.nodes[id].key.cmp(&key)).ok().map(|at| children[at])
    }

    /// The children of `dir` that sort after `marker`, the last name a listing returned.
    pub fn children_after(&self, dir: NodeId, marker: &[u16]) -> &[NodeId] {
        let key = fold(marker);
        let children = &self.nodes[dir].children;
        let start = children.partition_point(|&id| self.nodes[id].key <= key);
        &children[start..]
    }

    /// Look up a path as WinFsp gives it: `\`-separated, starting with `\` (`\` alone is the
    /// root). Empty components (`\a\\b`) are skipped.
    pub fn lookup(&self, path: &[u16]) -> Lookup {
        let components: Vec<&[u16]> = path.split(|&unit| unit == u16::from(b'\\')).filter(|part| !part.is_empty()).collect();
        let mut node = ROOT;
        for (i, component) in components.iter().enumerate() {
            if !self.nodes[node].is_dir() {
                return Lookup::PathNotFound;
            }
            match self.child(node, component) {
                Some(child) => node = child,
                None if i + 1 == components.len() => return Lookup::NotFound,
                None => return Lookup::PathNotFound,
            }
        }
        Lookup::Found(node)
    }

    /// The Windows path of a node, `\` for the root.
    pub fn windows_path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut node = id;
        while node != ROOT {
            parts.push(display(&self.nodes[node].name));
            node = self.nodes[node].parent;
        }
        parts.reverse();
        format!("\\{}", parts.join("\\"))
    }

    /// Every node whose Windows name differs from its server name, and why.
    pub fn renamed(&self) -> &[(NodeId, Rename)] {
        &self.renamed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::wide;
    use xs_fs::Time;

    fn attrs(kind: Kind, size: u64) -> Attrs {
        Attrs {
            kind,
            size,
            mode: 0o644,
            dev: 1,
            ino: size,
            mtime: Time::default(),
            atime: Time::default(),
            ctime: Time::default(),
            btime: None,
        }
    }

    fn entry(path: &[u8], kind: Kind) -> Entry {
        Entry { name: path.to_vec(), attrs: attrs(kind, path.len() as u64) }
    }

    fn tree() -> Tree {
        Tree::from_walk(
            attrs(Kind::Dir, 0),
            [
                entry(b"GameCube", Kind::Dir),
                entry(b"README", Kind::File),
                entry(b"dev", Kind::Other),
                entry(b"gamecube", Kind::Dir),
                // In byte order, as WALK sends them.
                entry(b"GameCube/GAME.iso", Kind::File),
                entry(b"GameCube/Game.ISO", Kind::File),
                entry(b"GameCube/Zelda: Wind Waker.rvz", Kind::File),
                entry(b"GameCube/game.iso", Kind::File),
                entry(b"gamecube/x", Kind::File),
                entry(b"README/impossible", Kind::File),
            ],
        )
    }

    fn names(tree: &Tree, dir: NodeId) -> Vec<String> {
        tree.children(dir).iter().map(|&id| display(&tree.node(id).name)).collect()
    }

    #[test]
    fn directories_list_in_case_insensitive_order_with_unique_names() {
        let tree = tree();
        assert_eq!(names(&tree, ROOT), ["GameCube", "gamecube~2", "README"]);
        let Lookup::Found(gc) = tree.lookup(&wide("\\GAMECUBE")) else { panic!() };
        // Byte order: "GAME.iso" < "Game.ISO" < "Zelda..." < "game.iso"; the first keeps
        // its name.
        assert_eq!(names(&tree, gc), ["GAME.iso", "Game~2.ISO", "game~3.iso", "Zelda\u{F03A} Wind Waker.rvz"]);
        assert_eq!(tree.node(gc).server_path, b"GameCube");
        let Lookup::Found(second) = tree.lookup(&wide("\\gamecube~2\\X")) else { panic!() };
        assert_eq!(tree.node(second).server_path, b"gamecube/x", "the renamed directory keeps its contents");
    }

    #[test]
    fn lookups_distinguish_missing_names_from_missing_paths() {
        let tree = tree();
        assert_eq!(tree.lookup(&wide("\\")), Lookup::Found(ROOT));
        assert_eq!(tree.lookup(&wide("")), Lookup::Found(ROOT));
        assert!(matches!(tree.lookup(&wide("\\readme")), Lookup::Found(_)));
        assert!(matches!(tree.lookup(&wide("\\GameCube\\\\game~3.ISO")), Lookup::Found(_)));
        assert_eq!(tree.lookup(&wide("\\nope")), Lookup::NotFound);
        assert_eq!(tree.lookup(&wide("\\GameCube\\nope")), Lookup::NotFound);
        assert_eq!(tree.lookup(&wide("\\nope\\x")), Lookup::PathNotFound);
        assert_eq!(tree.lookup(&wide("\\README\\x")), Lookup::PathNotFound, "a file is not a directory");
        assert_eq!(tree.lookup(&wide("\\dev")), Lookup::NotFound, "special files are left out");
    }

    #[test]
    fn listings_resume_after_a_marker_in_any_case() {
        let tree = tree();
        let Lookup::Found(gc) = tree.lookup(&wide("\\GameCube")) else { panic!() };
        let after: Vec<_> = tree.children_after(gc, &wide("game~2.iso")).iter().map(|&id| display(&tree.node(id).name)).collect();
        assert_eq!(after, ["game~3.iso", "Zelda\u{F03A} Wind Waker.rvz"]);
        assert_eq!(tree.children_after(gc, &wide("")).len(), 4);
        assert!(tree.children_after(gc, &wide("zzz")).is_empty());
        // A marker that is no longer there still resumes in order.
        assert_eq!(tree.children_after(gc, &wide("GAME.isn")).len(), 4);
    }

    #[test]
    fn renamed_entries_are_reported() {
        let tree = tree();
        let renamed: Vec<_> = tree.renamed().iter().map(|&(id, why)| (tree.windows_path(id), why)).collect();
        assert_eq!(
            renamed,
            [
                ("\\gamecube~2".to_string(), Rename::CaseCollision),
                ("\\GameCube\\Game~2.ISO".to_string(), Rename::CaseCollision),
                ("\\GameCube\\Zelda\u{F03A} Wind Waker.rvz".to_string(), Rename::Mapped),
                ("\\GameCube\\game~3.iso".to_string(), Rename::CaseCollision),
            ]
        );
    }
}
