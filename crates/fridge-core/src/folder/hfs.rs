//! HFS volumes: lay one out for a list of files, and read back the catalog
//! after the Mac has changed it. File contents are not handled here.
//!
//! Structures are from Inside Macintosh: Files, chapter 2.

use super::names::compare;
use std::collections::BTreeMap;

pub const ROOT: u32 = 2;
/// The first ID for files and folders.
pub const FIRST_ID: u32 = 16;
const BLOCK: usize = 512;
const MAX_ALLOC: u32 = 65_500;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fork {
    pub len: u32,
    /// First allocation block and count.
    pub extents: Vec<(u16, u16)>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Dir,
    File { locked: bool, data: Fork, rsrc: Fork },
}
/// A file or folder in the catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: u32,
    pub parent: u32,
    pub name: Vec<u8>,
    pub created: u32,
    pub modified: u32,
    /// Finder information, laid out as in macOS's com.apple.FinderInfo.
    pub finder: [u8; 32],
    pub body: Body,
}
impl Node {
    pub fn is_dir(&self) -> bool {
        self.body == Body::Dir
    }
    /// The data and resource fork. None for a folder.
    pub fn forks(&self) -> Option<[&Fork; 2]> {
        match &self.body {
            Body::Dir => None,
            Body::File { data, rsrc, .. } => Some([data, rsrc]),
        }
    }
}

/// Where things are on a volume, in 512-byte blocks from its start.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub blocks: u32,
    /// Where allocation block 0 starts.
    pub first: u32,
    /// Blocks in an allocation block.
    pub unit: u32,
    /// Number of allocation blocks.
    pub count: u32,
}
impl Layout {
    fn new(unit: u32, count: u32) -> Self {
        let first = 3 + count.div_ceil(4096);
        Self { blocks: first + count * unit + 2, first, unit, count }
    }
    pub fn block(&self, alloc: u32) -> u32 {
        self.first + alloc * self.unit
    }
}

pub struct Volume {
    pub layout: Layout,
    pub created: u32,
    pub clean: bool,
    /// Includes the root folder.
    pub nodes: BTreeMap<u32, Node>,
}

fn p16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_be_bytes());
}
fn p32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_be_bytes());
}
fn g16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}
fn g32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

// ---- writing ---------------------------------------------------------------------

fn catalog_key(parent: u32, name: &[u8]) -> Vec<u8> {
    let mut k = vec![6 + name.len() as u8, 0];
    k.extend(parent.to_be_bytes());
    k.push(name.len() as u8);
    k.extend(name);
    k
}
fn record(mut key: Vec<u8>, body: &[u8]) -> Vec<u8> {
    if key.len() % 2 != 0 {
        key.push(0);
    }
    key.extend(body);
    key
}
fn thread(id: u32, parent: u32, name: &[u8]) -> Vec<u8> {
    let mut b = [0; 46];
    b[0] = 3;
    p32(&mut b, 10, parent);
    b[14] = name.len() as u8;
    b[15..15 + name.len()].copy_from_slice(name);
    record(catalog_key(id, b""), &b)
}

struct TreeNode {
    kind: u8,
    height: u8,
    records: Vec<Vec<u8>>,
}
impl TreeNode {
    fn free(&self) -> usize {
        BLOCK - 14 - 2 - self.records.iter().map(|r| r.len() + 2).sum::<usize>()
    }
    fn bytes(&self, next: u32, previous: u32) -> [u8; BLOCK] {
        let mut b = [0; BLOCK];
        p32(&mut b, 0, next);
        p32(&mut b, 4, previous);
        (b[8], b[9]) = (self.kind, self.height);
        p16(&mut b, 10, self.records.len() as u16);
        let mut at = 14;
        for (i, r) in self.records.iter().enumerate() {
            p16(&mut b, BLOCK - 2 - 2 * i, at as u16);
            b[at..at + r.len()].copy_from_slice(r);
            at += r.len();
        }
        p16(&mut b, BLOCK - 2 - 2 * self.records.len(), at as u16);
        b
    }
}
/// The levels of a tree over sorted records, leaves first.
fn levels(records: Vec<Vec<u8>>, max_key: u8) -> Vec<Vec<TreeNode>> {
    let mut levels: Vec<Vec<TreeNode>> = vec![];
    let mut records = records;
    let mut base = 1; // node 0 is the header
    while !records.is_empty() {
        let height = levels.len() as u8 + 1;
        let kind = if height == 1 { 0xff } else { 0 };
        let mut level = vec![TreeNode { kind, height, records: vec![] }];
        for r in records {
            if level.last().unwrap().free() < r.len() + 2 {
                level.push(TreeNode { kind, height, records: vec![] });
            }
            level.last_mut().unwrap().records.push(r);
        }
        // An index record is the first key below, padded to its full length.
        records = vec![];
        if level.len() > 1 {
            for (i, n) in level.iter().enumerate() {
                let r = &n.records[0];
                let mut k = r[..=r[0] as usize].to_vec();
                k[0] = max_key;
                k.resize(max_key as usize + 1, 0);
                records.push(record(k, &(base + i as u32).to_be_bytes()));
            }
        }
        base += level.len() as u32;
        levels.push(level);
    }
    levels
}
/// A whole tree file of `total` nodes. Only the nodes in use are returned.
fn tree(levels: &[Vec<TreeNode>], max_key: u8, total: u32) -> Vec<[u8; BLOCK]> {
    let used: u32 = 1 + levels.iter().map(|l| l.len() as u32).sum::<u32>();
    // The header maps 2048 nodes, and each map node 3936 more.
    let maps = total.saturating_sub(2048).div_ceil(3936);
    let taken = used + maps;
    let mark = |first: u32, bytes: usize| -> Vec<u8> {
        let mut m = vec![0; bytes];
        for n in first..taken.min(first + bytes as u32 * 8) {
            m[(n - first) as usize / 8] |= 0x80 >> ((n - first) % 8);
        }
        m
    };
    let mut head = vec![0; 106];
    p16(&mut head, 0, levels.len() as u16);
    if !levels.is_empty() {
        p32(&mut head, 2, used - 1); // the root was made last
        p32(&mut head, 6, levels[0].iter().map(|n| n.records.len() as u32).sum());
        p32(&mut head, 10, 1);
        p32(&mut head, 14, levels[0].len() as u32);
    }
    p16(&mut head, 18, BLOCK as u16);
    p16(&mut head, 20, max_key as u16);
    p32(&mut head, 22, total);
    p32(&mut head, 26, total - taken);
    let header = TreeNode { kind: 1, height: 0, records: vec![head, vec![0; 128], mark(0, 256)] };
    let mut out = vec![header.bytes(if maps > 0 { used } else { 0 }, 0)];
    for level in levels {
        let base = out.len() as u32;
        for (i, n) in level.iter().enumerate() {
            let at = base + i as u32;
            let next = if i + 1 < level.len() { at + 1 } else { 0 };
            out.push(n.bytes(next, if i > 0 { at - 1 } else { 0 }));
        }
    }
    for i in 0..maps {
        let n = TreeNode { kind: 2, height: 0, records: vec![mark(2048 + i * 3936, 492)] };
        out.push(n.bytes(if i + 1 < maps { used + i + 1 } else { 0 }, 0));
    }
    out
}

fn catalog_record(n: &Node, unit_bytes: u32, valence: u16) -> Vec<u8> {
    let (a, b) = n.finder.split_at(16);
    let body = match &n.body {
        Body::Dir => {
            let mut r = vec![0; 70];
            r[0] = 1;
            p16(&mut r, 4, valence);
            p32(&mut r, 6, n.id);
            p32(&mut r, 10, n.created);
            p32(&mut r, 14, n.modified);
            r[22..38].copy_from_slice(a);
            r[38..54].copy_from_slice(b);
            r
        }
        Body::File { locked, data, rsrc } => {
            let mut r = vec![0; 102];
            r[0] = 2;
            r[2] = 0x80 | *locked as u8;
            r[4..20].copy_from_slice(a);
            p32(&mut r, 20, n.id);
            for (fork, len, ext) in [(data, 26, 74), (rsrc, 36, 86)] {
                p32(&mut r, len, fork.len);
                p32(&mut r, len + 4, fork.extents.iter().map(|e| e.1 as u32 * unit_bytes).sum());
                for (i, e) in fork.extents.iter().take(3).enumerate() {
                    p16(&mut r, ext + i * 4, e.0);
                    p16(&mut r, ext + i * 4 + 2, e.1);
                }
            }
            p32(&mut r, 44, n.created);
            p32(&mut r, 48, n.modified);
            r[56..72].copy_from_slice(b);
            r
        }
    };
    record(catalog_key(n.parent, &n.name), &body)
}

/// Lay out a volume for these nodes and give their forks a place. The first
/// node must be the root folder; its name is the volume's. Returns the blocks
/// that are not zero, or None if the files do not fit on a disk of 2 GB.
pub fn build(nodes: &mut [Node], next_id: u32) -> Option<(Layout, Vec<(u32, [u8; BLOCK])>)> {
    let bytes = |unit: u32| -> u64 {
        let forks = nodes.iter().filter_map(|n| n.forks()).flatten();
        forks.map(|f| (f.len as u64).next_multiple_of(unit as u64 * 512)).sum()
    };
    // The catalog can grow, but leave room so that it seldom has to.
    let catalog_nodes = (nodes.len() as u32 / 2 + 2048).next_multiple_of(64);
    let extents_nodes = 256;
    let trees = |unit: u32| [extents_nodes, catalog_nodes].map(|n| n.div_ceil(unit));
    // The smallest disk from 512 MB on that is at most half full. If there is
    // none, the largest if it has some room.
    let need = |unit: u32| bytes(unit) + trees(unit).iter().sum::<u32>() as u64 * unit as u64 * 512;
    let capacity = |unit: u32| MAX_ALLOC as u64 * unit as u64 * 512;
    let unit = [16, 32, 64]
        .into_iter()
        .find(|&u| need(u) * 2 <= capacity(u))
        .or_else(|| (need(64) + (16 << 20) <= capacity(64)).then_some(64))?;
    let layout = Layout::new(unit, MAX_ALLOC);
    let unit_bytes = unit * 512;

    let mut next = 0u32;
    let mut place = |bytes: u32| {
        let n = bytes.div_ceil(unit_bytes);
        next += n;
        (n > 0).then_some(((next - n) as u16, n as u16))
    };
    let [ext_units, cat_units] = trees(unit);
    let ext_at = place(ext_units * unit_bytes)?;
    let cat_at = place(cat_units * unit_bytes)?;
    let mut children: BTreeMap<u32, (u16, u16)> = BTreeMap::new(); // all, files only
    for n in nodes.iter_mut() {
        let c = children.entry(n.parent).or_default();
        c.0 += 1;
        if let Body::File { data, rsrc, .. } = &mut n.body {
            c.1 += 1;
            for f in [data, rsrc] {
                f.extents = place(f.len).into_iter().collect();
            }
        }
    }

    // Parents and names sort as the keys do. A thread has an empty name.
    let mut records: Vec<(u32, &[u8], Vec<u8>)> = vec![];
    for n in nodes.iter() {
        let valence = children.get(&n.id).map_or(0, |c| c.0);
        records.push((n.parent, &n.name, catalog_record(n, unit_bytes, valence)));
        if n.is_dir() {
            records.push((n.id, b"", thread(n.id, n.parent, &n.name)));
        }
    }
    records.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| compare(a.1, b.1)));
    let catalog = levels(records.into_iter().map(|r| r.2).collect(), 37);

    let mut out = vec![];
    let mut file = |at: (u16, u16), nodes: Vec<[u8; BLOCK]>| {
        let start = layout.block(at.0 as u32);
        out.extend(nodes.into_iter().enumerate().map(|(i, b)| (start + i as u32, b)));
    };
    file(ext_at, tree(&[], 7, ext_units * unit));
    file(cat_at, tree(&catalog, 37, cat_units * unit));

    let root = &nodes[0];
    let at_root = children.get(&ROOT).copied().unwrap_or_default();
    let dirs = nodes.iter().filter(|n| n.is_dir()).count() as u32 - 1;
    let mut m = [0; BLOCK];
    m[..2].copy_from_slice(b"BD");
    p32(&mut m, 2, root.created);
    p32(&mut m, 6, root.modified);
    p16(&mut m, 10, 0x100); // unmounted properly
    p16(&mut m, 12, at_root.1);
    p16(&mut m, 14, 3);
    p16(&mut m, 16, next as u16);
    p16(&mut m, 18, layout.count as u16);
    p32(&mut m, 20, unit_bytes);
    p32(&mut m, 24, unit_bytes * 4);
    p16(&mut m, 28, layout.first as u16);
    p32(&mut m, 30, next_id);
    p16(&mut m, 34, (layout.count - next) as u16);
    m[36] = root.name.len() as u8;
    m[37..37 + root.name.len()].copy_from_slice(&root.name);
    p32(&mut m, 74, ext_units * unit_bytes);
    p32(&mut m, 78, cat_units * unit_bytes);
    p16(&mut m, 82, at_root.0 - at_root.1);
    p32(&mut m, 84, nodes.len() as u32 - 1 - dirs);
    p32(&mut m, 88, dirs);
    for (at, units, len, ext) in [(ext_at, ext_units, 130, 134), (cat_at, cat_units, 146, 150)] {
        p32(&mut m, len, units * unit_bytes);
        p16(&mut m, ext, at.0);
        p16(&mut m, ext + 2, at.1);
    }
    out.push((2, m));
    out.push((layout.blocks - 2, m));
    for (i, block) in (0..next.div_ceil(4096)).enumerate() {
        let mut b = [0; BLOCK];
        for bit in 0..(next - block * 4096).min(4096) as usize {
            b[bit / 8] |= 0x80 >> (bit % 8);
        }
        out.push((3 + i as u32, b));
    }
    Some((layout, out))
}

// ---- reading ---------------------------------------------------------------------

/// Reads blocks of the volume.
pub type Reader<'a> = dyn FnMut(u32, &mut [u8]) -> std::io::Result<()> + 'a;

struct TreeFile {
    blocks: Vec<u32>,
}
impl TreeFile {
    fn new(layout: &Layout, extents: &[(u16, u16)]) -> Self {
        let units = extents.iter().flat_map(|e| e.0 as u32..e.0 as u32 + e.1 as u32);
        Self { blocks: units.flat_map(|u| (0..layout.unit).map(move |i| layout.block(u) + i)).collect() }
    }
    fn node(&self, read: &mut Reader, n: u32) -> Result<[u8; BLOCK], String> {
        let block = *self.blocks.get(n as usize).ok_or("a tree node is out of range")?;
        let mut b = [0; BLOCK];
        read(block, &mut b).map_err(|e| e.to_string())?;
        Ok(b)
    }
    /// All leaf records in order, as key and data.
    fn records(&self, read: &mut Reader) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let head = self.node(read, 0)?;
        if head[8] != 1 || g16(&head, 14 + 18) as usize != BLOCK {
            return Err("a tree has no header".into());
        }
        let expected = g32(&head, 14 + 6);
        let (mut at, last) = (g32(&head, 14 + 10), g32(&head, 14 + 14));
        let (mut previous, mut out) = (0, vec![]);
        while at != 0 {
            let b = self.node(read, at)?;
            // The back link also stops us from running in circles.
            if b[8] != 0xff || b[9] != 1 || g32(&b, 4) != previous {
                return Err("the leaves of a tree are not linked properly".into());
            }
            let n = g16(&b, 10) as usize;
            if n > 200 {
                return Err("a tree node has too many records".into());
            }
            for i in 0..n {
                let from = g16(&b, BLOCK - 2 - 2 * i) as usize;
                let to = g16(&b, BLOCK - 4 - 2 * i) as usize;
                if from < 14 || to <= from + 1 || to > BLOCK - 2 * (n + 1) {
                    return Err("a tree record is out of place".into());
                }
                let r = &b[from..to];
                let key = r[0] as usize + 1;
                let data = key.next_multiple_of(2);
                if data >= r.len() {
                    return Err("a tree record is too short".into());
                }
                out.push((r[..key].to_vec(), r[data..].to_vec()));
            }
            previous = at;
            at = g32(&b, 0);
        }
        if previous != last || out.len() as u32 != expected {
            return Err("a tree does not have the records it should".into());
        }
        Ok(out)
    }
}

fn extents(b: &[u8]) -> Vec<(u16, u16)> {
    (0..3).map(|i| (g16(b, i * 4), g16(b, i * 4 + 2))).filter(|e| e.1 != 0).collect()
}

/// Read the catalog. Fails if anything does not add up, which is normal while
/// the Mac is in the middle of a change.
pub fn parse(read: &mut Reader) -> Result<Volume, String> {
    let mut m = [0; BLOCK];
    read(2, &mut m).map_err(|e| e.to_string())?;
    if &m[..2] != b"BD" {
        return Err("this is not an HFS volume".into());
    }
    let unit_bytes = g32(&m, 20);
    let layout = Layout {
        blocks: 0,
        first: g16(&m, 28) as u32,
        unit: unit_bytes / 512,
        count: g16(&m, 18) as u32,
    };
    if unit_bytes == 0 || unit_bytes % 512 != 0 || unit_bytes > 1 << 20 {
        return Err("the volume has a bad block size".into());
    }
    let mut used = vec![false; layout.count as usize];
    let mut claim = |extents: &[(u16, u16)]| {
        for &(start, n) in extents {
            for u in start as usize..start as usize + n as usize {
                if u >= used.len() || std::mem::replace(&mut used[u], true) {
                    return Err("two files share a block, or one is outside the volume".to_string());
                }
            }
        }
        Ok(())
    };
    // The rest of a fork that has more than three extents, by file, fork and
    // position in the fork.
    let mut overflow: BTreeMap<(u32, u8, u16), Vec<(u16, u16)>> = BTreeMap::new();
    let first = extents(&m[134..146]);
    claim(&first)?;
    for (k, d) in TreeFile::new(&layout, &first).records(read)? {
        if k.len() != 8 || d.len() < 12 {
            return Err("an extents record has a bad size".into());
        }
        overflow.insert((g32(&k, 2), k[1], g16(&k, 6)), extents(&d));
    }
    let mut whole = |id: u32, fork: u8, mut list: Vec<(u16, u16)>, physical: u32| {
        let mut have: u32 = list.iter().map(|e| e.1 as u32).sum();
        while have * layout.unit < physical / 512 {
            let more = overflow.get(&(id, fork, have as u16)).ok_or("part of a file is missing")?;
            have += more.iter().map(|e| e.1 as u32).sum::<u32>();
            if more.is_empty() {
                return Err("part of a file is missing".to_string());
            }
            list.extend(more);
        }
        claim(&list)?;
        Ok(list)
    };
    let catalog = whole(4, 0, extents(&m[150..162]), g32(&m, 146))?;

    let mut nodes = BTreeMap::new();
    let mut threads = BTreeMap::new();
    let mut last: Option<(u32, Vec<u8>)> = None;
    for (k, d) in TreeFile::new(&layout, &catalog).records(read)? {
        if k.len() < 7 || k.len() < 7 + k[6] as usize || k[6] > 31 {
            return Err("a catalog key has a bad size".into());
        }
        let (parent, name) = (g32(&k, 2), k[7..7 + k[6] as usize].to_vec());
        if last.as_ref().is_some_and(|l| l.0.cmp(&parent).then_with(|| compare(&l.1, &name)).is_ge()) {
            return Err("the catalog is out of order".into());
        }
        let node = match (d[0], d.len()) {
            (1, 70..) => {
                let mut finder = [0; 32];
                finder.copy_from_slice(&d[22..54]);
                let (id, created, modified) = (g32(&d, 6), g32(&d, 10), g32(&d, 14));
                Some(Node { id, parent, name: name.clone(), created, modified, finder, body: Body::Dir })
            }
            (2, 102..) => {
                let mut finder = [0; 32];
                finder[..16].copy_from_slice(&d[4..20]);
                finder[16..].copy_from_slice(&d[56..72]);
                let id = g32(&d, 20);
                let mut fork = |kind, len: usize, ext: usize| {
                    let (logical, physical) = (g32(&d, len), g32(&d, len + 4));
                    if logical > physical {
                        return Err("a file is longer than its space".to_string());
                    }
                    Ok(Fork { len: logical, extents: whole(id, kind, extents(&d[ext..ext + 12]), physical)? })
                };
                let (data, rsrc) = (fork(0, 26, 74)?, fork(0xff, 36, 86)?);
                Some(Node {
                    id,
                    parent,
                    name: name.clone(),
                    created: g32(&d, 44),
                    modified: g32(&d, 48),
                    finder,
                    body: Body::File { locked: d[2] & 1 != 0, data, rsrc },
                })
            }
            (3, 46..) => {
                threads.insert(parent, g32(&d, 10));
                None
            }
            (4, _) => None,
            _ => return Err("a catalog record is of an unknown kind".into()),
        };
        if let Some(n) = node {
            if nodes.insert(n.id, n).is_some() {
                return Err("two files have the same number".into());
            }
        }
        last = Some((parent, name));
    }
    for n in nodes.values() {
        if n.is_dir() && threads.get(&n.id) != Some(&n.parent) {
            return Err("a folder has no thread record".into());
        }
        // Every way up must end at the root.
        let (mut at, mut steps) = (n, 0);
        while at.id != ROOT {
            at = nodes.get(&at.parent).filter(|p| p.is_dir()).ok_or("a folder is missing")?;
            steps += 1;
            if steps > 1000 {
                return Err("a folder is inside itself".into());
            }
        }
    }
    if !nodes.contains_key(&ROOT) {
        return Err("the root folder is missing".into());
    }
    Ok(Volume { layout, created: g32(&m, 2), clean: g16(&m, 10) & 0x100 != 0, nodes })
}
