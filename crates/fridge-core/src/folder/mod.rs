//! A folder on the host as a hard disk.
//!
//! The Mac sees an HFS disk with our own driver on it, so this works with any
//! system and needs nothing installed. The disk is made up: its catalog is laid
//! out from the folder, and file contents are read from the host when the Mac
//! asks for them. What the Mac writes is kept in memory. Once the Mac has been
//! quiet for a moment, `sync` reads the catalog back, compares it with what it
//! was, and makes the same changes in the folder.
//!
//! Changes on the host show up after the Mac lets go of the disk (its icon is
//! dragged to the Trash): the driver then asks for a `reload` and mounts it
//! again.

mod hfs;
mod host;
mod names;
mod saved;

use crate::disk::Disk;
use fridge_cpu::state::{Loaded, Reader};
use hfs::{Body, Layout, Node, ROOT};
use host::Stamp;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DRIVER: &[u8] = include_bytes!("driver.bin");
const DRIVER_AT: u32 = 64;
/// The first block of the volume. driver.s has it too.
pub(crate) const PART: u32 = 96;
const MAX_ITEMS: usize = 30_000;

/// What the Finder and the system keep on every disk. These stay on the made-up
/// disk and never reach the folder.
const PRIVATE: &[(&[u8], bool)] = &[
    (b"Desktop", false),
    (b"Desktop DB", false),
    (b"Desktop DF", false),
    (b"AppleShare PDS", false),
    (b"OpenFolderListDF\r", false),
    (b"Shutdown Check", false),
    (b"VM Storage", false),
    (b"Trash", true),
    (b"Network Trash Folder", true),
    (b"Temporary Items", true),
    (b"Cleanup At Startup", true),
    (b"Move&Rename", true),
    (b"TheVolumeSettingsFolder", true),
    (b"TheFindByContentFolder", true),
];

/// The resource fork of an empty Desktop file. It holds the Finder's version
/// as string 0: a header, the string at 256, and the map after it.
fn desktop_file() -> [u8; 512] {
    let mut b = [0; 512];
    let mut put = |at: usize, d: &[u8]| b[at..at + d.len()].copy_from_slice(d);
    put(0, &[0, 0, 1, 0, 0, 0, 1, 15, 0, 0, 0, 15, 0, 0, 0, 50]);
    put(256, b"\0\0\0\x0b\x0aFinder 1.0");
    put(271 + 24, &[0, 28, 0, 50, 0, 0]);
    put(271 + 30, b"STR \0\0\0\x0a\0\0\xff\xff\x04");
    b
}
const DESKTOP_LEN: u32 = 321;

/// Type and creator for host files that have none, by extension.
const TYPES: &[(&str, &[u8; 8])] = &[
    ("txt", b"TEXTttxt"),
    ("text", b"TEXTttxt"),
    ("md", b"TEXTttxt"),
    ("c", b"TEXTttxt"),
    ("h", b"TEXTttxt"),
    ("p", b"TEXTttxt"),
    ("htm", b"TEXTttxt"),
    ("html", b"TEXTttxt"),
    ("csv", b"TEXTttxt"),
    ("hqx", b"TEXTSITx"),
    ("sit", b"SIT!SIT!"),
    ("sitx", b"SITXSITx"),
    ("sea", b"APPLaust"),
    ("cpt", b"PACTCPCT"),
    ("bin", b"BINASITx"),
    ("zip", b"ZIP ZIP "),
    ("img", b"dImgdCpy"),
    ("image", b"dImgdCpy"),
    ("smi", b"APPLoneb"),
    ("gif", b"GIFfogle"),
    ("jpg", b"JPEGogle"),
    ("jpeg", b"JPEGogle"),
    ("pct", b"PICTttxt"),
    ("pict", b"PICTttxt"),
    ("tif", b"TIFFogle"),
    ("tiff", b"TIFFogle"),
    ("mov", b"MooVTVOD"),
    ("aif", b"AIFFTVOD"),
    ("aiff", b"AIFFTVOD"),
    ("wav", b"WAVETVOD"),
    ("mid", b"MidiTVOD"),
    ("pdf", b"PDF CARO"),
    ("doc", b"W6BNMSWD"),
    ("rtf", b"TEXTMSWD"),
];

/// Moves a host file or folder to the Trash.
pub type Trash = Box<dyn Fn(&Path) -> Result<(), String> + Send>;

#[derive(Default)]
pub struct Options {
    pub read_only: bool,
    /// Seconds to add to UTC for the Mac's clock.
    pub utc_offset: i64,
    /// Without this, what the Mac deletes is gone for good.
    pub trash: Option<Trash>,
}

/// Where an item is on the host.
#[derive(Clone, Debug, Default)]
struct Place {
    parent: u32,
    name: String,
    /// The Mac name that `name` stands for.
    mac: Vec<u8>,
    stamp: Stamp,
}
struct Item {
    node: Node,
    place: Option<Place>,
    /// The contents are only in memory, not in the host file.
    loose: bool,
}

/// Blocks in memory, in pieces of 64.
#[derive(Default)]
struct Overlay(HashMap<u32, (u64, Box<[u8; 64 * 512]>)>);
impl Overlay {
    fn get(&self, block: u32) -> Option<&[u8]> {
        let (valid, data) = self.0.get(&(block / 64))?;
        let i = block as usize % 64;
        (valid >> i & 1 != 0).then(|| &data[i * 512..][..512])
    }
    fn has(&self, block: u32) -> bool {
        self.0.get(&(block / 64)).is_some_and(|c| c.0 >> (block % 64) & 1 != 0)
    }
    fn put(&mut self, block: u32, data: &[u8]) {
        let c = self.0.entry(block / 64).or_insert_with(|| (0, Box::new([0; 64 * 512])));
        let i = block as usize % 64;
        c.0 |= 1 << i;
        c.1[i * 512..][..512].copy_from_slice(data);
    }
    fn drop(&mut self, block: u32) {
        if let Some(c) = self.0.get_mut(&(block / 64)) {
            c.0 &= !(1 << (block % 64));
            if c.0 == 0 {
                self.0.remove(&(block / 64));
            }
        }
    }
}

/// Allocation blocks whose contents are in a host file.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    count: u32,
    id: u32,
    rsrc: bool,
    offset: u64,
}

pub struct FolderDisk {
    root: PathBuf,
    options: Options,
    layout: Layout,
    created: u32,
    items: BTreeMap<u32, Item>,
    overlay: Overlay,
    runs: BTreeMap<u32, Run>,
    /// Recently read host files.
    open: Vec<((u32, bool), host::Fork)>,
    /// Counts writes: all, at the last check, and at the last sync.
    writes: u64,
    checked: u64,
    synced: u64,
    /// Something could not be copied to the folder yet.
    failed: bool,
    messages: Vec<String>,
    said: HashSet<String>,
}

impl FolderDisk {
    pub fn open(root: &Path, options: Options) -> Result<Self, String> {
        let mut d = Self {
            root: root.to_path_buf(),
            options,
            layout: Layout::default(),
            created: 0,
            items: BTreeMap::new(),
            overlay: Overlay::default(),
            runs: BTreeMap::new(),
            open: vec![],
            writes: 0,
            checked: 0,
            synced: 0,
            failed: false,
            messages: vec![],
            said: HashSet::new(),
        };
        d.load()?;
        Ok(d)
    }

    fn say(&mut self, m: String) {
        if self.said.insert(m.clone()) {
            self.messages.push(m);
        }
    }

    // ---- from the folder to the disk -------------------------------------------

    /// Read the folder and make a new disk of it.
    fn load(&mut self) -> Result<(), String> {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        // The Mac tells disks apart by this date, so it must never repeat.
        let created = (now + 2_082_844_800 + self.options.utc_offset) as u32 + COUNTER.fetch_add(1, Ordering::Relaxed);
        let (mut items, skipped) = self.scan(created)?;
        if self.options.read_only {
            // System 6 refuses a locked disk on which it cannot make this file.
            let mut finder = [0; 32];
            finder[..10].copy_from_slice(b"FNDRERIK\x40\0"); // invisible
            let fork = |len| hfs::Fork { len, extents: vec![] };
            let body = Body::File { locked: false, data: fork(0), rsrc: fork(DESKTOP_LEN) };
            let id = hfs::FIRST_ID + items.len() as u32 - 1;
            let name = b"Desktop".to_vec();
            let node = Node { id, parent: ROOT, name, created, modified: created, finder, body };
            items.push(Item { node, place: None, loose: true });
        }
        let mut nodes: Vec<Node> = items.iter().map(|i| i.node.clone()).collect();
        let next = hfs::FIRST_ID + nodes.len() as u32;
        let shown = self.root.display();
        let (layout, blocks) = hfs::build(&mut nodes, next)
            .ok_or_else(|| format!("{shown} has more in it than a 2 GB Mac disk can hold. Choose a smaller folder."))?;
        for (i, n) in items.iter_mut().zip(nodes) {
            i.node = n;
        }
        self.layout = layout;
        self.created = created;
        self.overlay = Overlay::default();
        for (b, data) in partition_map(layout.blocks) {
            self.overlay.put(b, &data);
        }
        for (b, data) in blocks {
            self.overlay.put(PART + b, &data);
        }
        if let Some([_, f]) = items.last().filter(|i| i.loose).and_then(|i| i.node.forks()) {
            let b = self.blocks_of(f)[0];
            self.overlay.put(b, &desktop_file());
        }
        self.items = items.into_iter().map(|i| (i.node.id, i)).collect();
        self.map();
        (self.checked, self.synced, self.failed) = (self.writes, self.writes, false);
        if let Some(first) = skipped.first() {
            let rest = if skipped.len() > 1 { format!(" and {} more", skipped.len() - 1) } else { String::new() };
            self.say(format!("Not shown on the Mac's disk: {first}{rest}."));
        }
        Ok(())
    }

    fn scan(&self, created: u32) -> Result<(Vec<Item>, Vec<String>), String> {
        let offset = self.options.utc_offset;
        let bad = |p: &Path, e: io::Error| format!("{}: {e}", p.display());
        let title = self.root.canonicalize().map_err(|e| bad(&self.root, e))?;
        let title = title.file_name().map_or("Host".into(), |n| n.to_string_lossy().into_owned());
        let (mut name, _) = names::to_mac(&title);
        name.truncate(27);
        let root = Node {
            id: ROOT,
            parent: 1,
            name,
            created,
            modified: created,
            finder: host::finder_info(&self.root),
            body: Body::Dir,
        };
        let mut items = vec![Item { node: root, place: None, loose: false }];
        let mut skipped = vec![];
        let mut todo = vec![(ROOT, self.root.clone())];
        while let Some((parent, dir)) = todo.pop() {
            let list = std::fs::read_dir(&dir).and_then(|l| l.collect::<io::Result<Vec<_>>>());
            let mut list = match list {
                Ok(l) => l,
                Err(e) if parent == ROOT => return Err(bad(&dir, e)),
                Err(e) => {
                    skipped.push(bad(&dir, e));
                    continue;
                }
            };
            list.sort_by_key(|e| e.file_name());
            let mut taken: HashSet<Vec<u8>> = HashSet::new();
            for e in list {
                let path = e.path();
                let file_name = e.file_name();
                if file_name.as_encoded_bytes().starts_with(b".") {
                    continue;
                }
                let (Some(host_name), Ok(meta)) = (file_name.to_str(), path.symlink_metadata()) else {
                    skipped.push(file_name.to_string_lossy().into_owned());
                    continue;
                };
                let rsrc = if meta.is_file() { host::rsrc_len(&path) } else { 0 };
                let too_big = meta.is_file() && meta.len().max(rsrc) > i32::MAX as u64;
                if !(meta.is_file() || meta.is_dir()) || too_big {
                    skipped.push(host_name.into());
                    continue;
                }
                let (mut name, _) = names::to_mac(host_name);
                if parent == ROOT && PRIVATE.iter().any(|p| names::compare(p.0, &name).is_eq()) {
                    name.push(b'#');
                }
                // Two host names can look the same to the Mac.
                let fold = |n: &[u8]| n.iter().map(|&c| names::order(c)).collect::<Vec<u8>>();
                let mut turn = 1;
                while !taken.insert(fold(&name)) {
                    name = names::shorten(&name, host_name, turn);
                    turn += 1;
                }
                let id = hfs::FIRST_ID + items.len() as u32 - 1;
                let (created, modified) = host::dates(&meta, offset);
                let mut finder = host::finder_info(&path);
                let body = if meta.is_dir() {
                    todo.push((id, path.clone()));
                    Body::Dir
                } else {
                    if finder[..8] == [0; 8] {
                        let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
                        let known = TYPES.iter().find(|t| Some(t.0) == extension.as_deref());
                        finder[..8].copy_from_slice(known.map_or(b"????????", |t| t.1));
                    }
                    let fork = |len: u64| hfs::Fork { len: len as u32, extents: vec![] };
                    let locked = meta.permissions().readonly();
                    Body::File { locked, data: fork(meta.len()), rsrc: fork(rsrc) }
                };
                let stamp = if meta.is_dir() { Stamp::default() } else { Stamp::of(&path).unwrap_or_default() };
                let place = Some(Place { parent, name: host_name.into(), mac: name.clone(), stamp });
                let node = Node { id, parent, name, created, modified, finder, body };
                items.push(Item { node, place, loose: false });
                if items.len() > MAX_ITEMS {
                    let shown = self.root.display();
                    return Err(format!("{shown} has more than {MAX_ITEMS} files in it. Choose a smaller folder."));
                }
            }
        }
        Ok((items, skipped))
    }

    /// Work out which blocks come from host files.
    fn map(&mut self) {
        self.runs.clear();
        let bytes = self.layout.unit as u64 * 512;
        for i in self.items.values().filter(|i| !i.loose && i.place.is_some()) {
            for (rsrc, f) in i.node.forks().into_iter().flatten().enumerate() {
                let mut offset = 0;
                for &(start, count) in &f.extents {
                    let run = Run { count: count as u32, id: i.node.id, rsrc: rsrc == 1, offset };
                    self.runs.insert(start as u32, run);
                    offset += count as u64 * bytes;
                }
            }
        }
    }

    // ---- blocks ------------------------------------------------------------------

    /// The host file behind a block, the position in it, and for how many
    /// blocks it goes on.
    fn source(&self, block: u32) -> Option<(u32, bool, u64, u32)> {
        let at = block.checked_sub(PART + self.layout.first)?;
        let alloc = at / self.layout.unit;
        let (&start, r) = self.runs.range(..=alloc).next_back()?;
        let within = at - start * self.layout.unit;
        let left = (r.count * self.layout.unit).checked_sub(within).filter(|&n| n > 0)?;
        Some((r.id, r.rsrc, r.offset + within as u64 * 512, left))
    }
    fn read_blocks(&mut self, block: u32, out: &mut [u8]) -> io::Result<()> {
        let n = out.len() as u32 / 512;
        let mut i = 0;
        while i < n {
            let b = block + i;
            let to = &mut out[i as usize * 512..];
            if let Some(d) = self.overlay.get(b) {
                to[..512].copy_from_slice(d);
                i += 1;
            } else if let Some((id, rsrc, at, left)) = self.source(b) {
                let mut count = 1;
                while count < left.min(n - i) && !self.overlay.has(b + count) {
                    count += 1;
                }
                self.read_host(id, rsrc, at, &mut to[..count as usize * 512])?;
                i += count;
            } else {
                to[..512].fill(0);
                i += 1;
            }
        }
        Ok(())
    }
    fn read_host(&mut self, id: u32, rsrc: bool, at: u64, out: &mut [u8]) -> io::Result<()> {
        let key = (id, rsrc);
        let i = match self.open.iter().position(|o| o.0 == key) {
            Some(i) => i,
            None => {
                let path = self.path(id);
                let f = host::Fork::open(&path, rsrc).inspect_err(|e| {
                    let m = format!("Could not read {}: {e}", path.display());
                    self.say(m);
                })?;
                if self.open.len() >= 8 {
                    self.open.remove(0);
                }
                self.open.push((key, f));
                self.open.len() - 1
            }
        };
        self.open[i].1.read(at, out)
    }

    // ---- from the disk to the folder ---------------------------------------------

    fn path(&self, id: u32) -> PathBuf {
        match self.items.get(&id).and_then(|i| i.place.as_ref()) {
            _ if id == ROOT => self.root.clone(),
            Some(p) => self.path(p.parent).join(&p.name),
            None => self.root.join("\0"), // no file can have this name
        }
    }
    /// Whether an item is on the host: a folder that is not cannot take others.
    fn hosted(&self, id: u32) -> bool {
        id == ROOT || self.items.get(&id).is_some_and(|i| i.place.is_some())
    }
    /// Whether an item is, or is inside, something only the Mac should see.
    fn private(&self, id: u32) -> bool {
        let mut n = &self.items[&id].node;
        while n.id != ROOT && n.parent != ROOT {
            n = &self.items[&n.parent].node;
        }
        PRIVATE.iter().any(|p| names::compare(p.0, &n.name).is_eq() && p.1 == n.is_dir())
    }
    fn blocks_of(&self, f: &hfs::Fork) -> Vec<u32> {
        let units = f.extents.iter().flat_map(|e| e.0 as u32..e.0 as u32 + e.1 as u32);
        units
            .flat_map(|u| (0..self.layout.unit).map(move |i| (u, i)))
            .map(|(u, i)| PART + self.layout.block(u) + i)
            .collect()
    }

    /// Bring the blocks of a file into memory: all of them, or only those that
    /// do not come from the same place in the file's own host file.
    fn fetch(&mut self, id: u32, all: bool) -> io::Result<()> {
        let forks = self.items[&id].node.forks().map(|f| f.map(|f| self.blocks_of(f))).unwrap_or_default();
        for (rsrc, blocks) in forks.into_iter().enumerate() {
            for (i, b) in blocks.into_iter().enumerate() {
                let Some((from, r, at, _)) = self.source(b) else { continue };
                if self.overlay.has(b) || !all && (from, r, at) == (id, rsrc == 1, i as u64 * 512) {
                    continue;
                }
                let mut d = [0; 512];
                self.read_host(from, r, at, &mut d)?;
                self.overlay.put(b, &d);
            }
        }
        Ok(())
    }

    /// Bring the folder up to date with the catalog. `last` means that this is
    /// the last chance.
    fn apply(&mut self, volume: hfs::Volume, last: bool) {
        let all: Vec<u32> = volume.nodes.keys().copied().collect();
        let gone: BTreeSet<u32> = self.items.keys().filter(|id| !volume.nodes.contains_key(id)).copied().collect();
        let mut before: HashMap<u32, Node> = HashMap::new();
        for (id, node) in volume.nodes {
            match self.items.get_mut(&id) {
                Some(i) => _ = before.insert(id, std::mem::replace(&mut i.node, node)),
                None => _ = self.items.insert(id, Item { node, place: None, loose: true }),
            }
        }
        // Before any host file changes: files may have swapped blocks.
        for &id in &all {
            if let Err(e) = self.fetch(id, false) {
                let m = format!("Could not read {}: {e}", names::text(&self.items[&id].node.name));
                self.say(m);
            }
        }

        // From the top down, so that a folder is in place before its contents.
        let depth = |me: &Self, mut id: u32| {
            let mut n = 0;
            while id != ROOT {
                id = me.items[&id].node.parent;
                n += 1;
            }
            n
        };
        let mut public: Vec<u32> = all.iter().copied().filter(|&id| id != ROOT && !self.private(id)).collect();
        public.sort_by_cached_key(|&id| depth(self, id));

        // Many programs save by writing a new file and deleting the old one.
        for &id in &public {
            let n = &self.items[&id].node;
            if n.is_dir() || self.hosted(id) {
                continue;
            }
            let old = gone.iter().copied().find(|g| {
                let old = &self.items[g];
                let same = |p: &Place| p.parent == n.parent && names::compare(&p.mac, &n.name).is_eq();
                !old.node.is_dir() && old.place.as_ref().is_some_and(same)
            });
            if let Some(old) = old {
                let place = self.items.get_mut(&old).unwrap().place.take();
                self.items.get_mut(&id).unwrap().place = place;
            }
        }
        for &id in &public {
            if let Err(e) = self.settle(id, &gone) {
                self.fail(id, e);
            }
        }
        self.delete(&gone);
        for &id in &public {
            if self.items[&id].node.is_dir() {
                self.write_info(id, before.get(&id));
            } else if let Err(e) = self.write_file(id, before.get(&id), volume.clean, last) {
                let _ = self.fetch(id, true);
                self.items.get_mut(&id).unwrap().loose = true;
                self.fail(id, e);
            }
        }
        self.write_info(ROOT, before.get(&ROOT));
        // Contents of private files stay in memory once they change.
        for &id in all.iter().filter(|id| !public.contains(id)) {
            let i = &self.items[&id];
            let same = before.get(&id).is_some_and(|b| b.body == i.node.body);
            if !i.loose && !i.node.is_dir() && (!same || self.touched(id)) && self.fetch(id, true).is_ok() {
                self.items.get_mut(&id).unwrap().loose = true;
            }
        }
        self.open.clear();
        self.map();
    }
    fn fail(&mut self, id: u32, e: io::Error) {
        self.failed = true;
        let m = format!("Could not save {} in {}: {e}", names::text(&self.items[&id].node.name), self.root.display());
        self.say(m);
    }

    /// Put an item where the Mac has it: make new folders, and move or rename
    /// what is already on the host.
    fn settle(&mut self, id: u32, gone: &BTreeSet<u32>) -> io::Result<()> {
        let i = &self.items[&id];
        let (parent, mac, dir) = (i.node.parent, i.node.name.clone(), i.node.is_dir());
        let name = match &i.place {
            Some(p) if p.mac == mac => p.name.clone(),
            _ => names::to_host(&mac),
        };
        if !self.hosted(parent) {
            return Err(io::Error::other("its folder is missing"));
        }
        if let Some(p) = i.place.clone() {
            if p.parent != parent || p.name != name {
                let from = self.path(id);
                let name = self.vacate(parent, name, Some(id), gone)?;
                host::rename(&from, &self.path(parent).join(&name))?;
                self.items.get_mut(&id).unwrap().place = Some(Place { parent, name, mac, stamp: p.stamp });
            }
        } else if dir {
            let name = self.vacate(parent, name, None, gone)?;
            std::fs::create_dir(self.path(parent).join(&name))?;
            self.items.get_mut(&id).unwrap().place = Some(Place { parent, name, mac, stamp: Stamp::default() });
        }
        Ok(())
    }
    /// Make a name free, or find another if a file we do not know has it.
    fn vacate(&mut self, parent: u32, name: String, me: Option<u32>, gone: &BTreeSet<u32>) -> io::Result<String> {
        let folder = self.path(parent);
        let taken = |n: &str| folder.join(n).symlink_metadata().is_ok();
        if !taken(&name) {
            return Ok(name);
        }
        let other =
            |mark: &str| {
                let p = Path::new(&name);
                let stem = p.file_stem().unwrap_or_default().to_string_lossy();
                let extension = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                (1..)
                    .map(|i| {
                        if i == 1 {
                            format!("{stem} {mark}{extension}")
                        } else {
                            format!("{stem} {mark} {i}{extension}")
                        }
                    })
                    .find(|n| !taken(n))
                    .unwrap()
            };
        let folded = name.to_lowercase();
        let owner = self
            .items
            .iter()
            .find(|(_, i)| i.place.as_ref().is_some_and(|p| p.parent == parent && p.name.to_lowercase() == folded));
        match owner.map(|(&id, i)| (id, i.node.is_dir())) {
            Some((id, _)) if Some(id) == me => {}
            Some((id, false)) if gone.contains(&id) => {
                self.discard(id).map_err(io::Error::other)?;
                self.items.get_mut(&id).unwrap().place = None;
            }
            // It will be moved or deleted in its own turn.
            Some((id, _)) => {
                let aside = other("(old)");
                host::rename(&folder.join(&name), &folder.join(&aside))?;
                let p = self.items.get_mut(&id).unwrap().place.as_mut().unwrap();
                (p.name, p.mac) = (aside, vec![]);
            }
            None => {
                let new = other("(Mac)");
                let m = format!(
                    "{} was already in the folder. The Mac's version was saved as {new}.",
                    folder.join(&name).display()
                );
                self.say(m);
                return Ok(new);
            }
        }
        Ok(name)
    }

    /// Remove a file or folder from the host. A folder goes as a whole to the
    /// Trash; without one, only what the Mac knew about is deleted.
    fn discard(&mut self, id: u32) -> Result<(), String> {
        let path = self.path(id);
        self.open.retain(|o| o.0 .0 != id);
        if path.symlink_metadata().is_err() {
            return Ok(());
        }
        if let Some(trash) = &self.options.trash {
            return trash(&path);
        }
        let dir = self.items[&id].node.is_dir();
        if dir {
            let inside: Vec<u32> = self.inside(id);
            for i in inside {
                self.discard(i)?;
            }
        }
        host::remove(&path, dir).map_err(|e| e.to_string())
    }
    /// What the host folder with this ID holds, as far as we know.
    fn inside(&self, id: u32) -> Vec<u32> {
        let within = |i: &&u32| self.items[i].place.as_ref().is_some_and(|p| p.parent == id);
        self.items.keys().filter(within).copied().collect()
    }
    fn delete(&mut self, gone: &BTreeSet<u32>) {
        // Folders that still hold something the Mac has not deleted.
        let mut keep = HashSet::new();
        for (id, i) in &self.items {
            let mut place = i.place.as_ref().filter(|_| !gone.contains(id));
            while let Some(p) = place {
                keep.insert(p.parent);
                place = self.items.get(&p.parent).and_then(|i| i.place.as_ref());
            }
        }
        for &id in gone {
            let Some(p) = self.items[&id].place.as_ref() else { continue };
            // Its folder takes it along.
            let parent = p.parent;
            if gone.contains(&parent) && !keep.contains(&parent) && self.hosted(parent) {
                continue;
            }
            if !keep.contains(&id) {
                if let Err(e) = self.discard(id) {
                    let m = format!("Could not delete {}: {e}", self.path(id).display());
                    self.say(m);
                }
            }
        }
        self.items.retain(|id, _| !gone.contains(id) || keep.contains(id));
    }

    /// Whether the Mac has written to a file's blocks since they were synced.
    fn touched(&self, id: u32) -> bool {
        let forks = self.items[&id].node.forks().into_iter().flatten();
        forks.flat_map(|f| self.blocks_of(f)).any(|b| self.overlay.has(b))
    }
    fn write_info(&mut self, id: u32, before: Option<&Node>) {
        let i = &self.items[&id];
        if before.map_or([0; 32], |b| b.finder) != i.node.finder && self.hosted(id) {
            // Not worth a message: folders work without it.
            let _ = host::set_finder_info(&self.path(id), &i.node.finder);
        }
    }
    fn write_file(&mut self, id: u32, before: Option<&Node>, clean: bool, last: bool) -> io::Result<()> {
        let node = self.items[&id].node.clone();
        let (parent, loose) = (node.parent, self.items[&id].loose);
        let changed = loose || before.is_none_or(|b| b.body != node.body) || self.touched(id);
        if !changed && before.is_some_and(|b| b.finder == node.finder && b.modified == node.modified) {
            return Ok(());
        }
        if !changed {
            let path = self.path(id);
            let known = self.items[&id].place.as_ref().map(|p| p.stamp);
            let _ = host::set_finder_info(&path, &node.finder);
            // Leave the date of a file alone that has changed on the host.
            if before.is_some_and(|b| b.modified != node.modified) && Stamp::of(&path).ok() == known {
                let _ = host::set_dates(&path, node.created, node.modified, self.options.utc_offset);
                if let (Ok(s), Some(p)) = (Stamp::of(&path), &mut self.items.get_mut(&id).unwrap().place) {
                    p.stamp = s;
                }
            }
            return Ok(());
        }
        // Blocks have changed, but the catalog does not say so. Either a program
        // still has the file open, or the blocks already belong to another file
        // and the catalog is not up to date. Wait to find out.
        let mut doubtful = !loose && before == Some(&node);
        if doubtful && !last {
            return Ok(());
        }
        doubtful &= !clean;

        if !self.hosted(parent) {
            return Err(io::Error::other("its folder is missing"));
        }
        if let Some(p) = self.items[&id].place.clone() {
            let there = Stamp::of(&self.path(id));
            if doubtful || there.as_ref().is_ok_and(|s| *s != p.stamp) {
                // Keep both.
                self.fetch(id, true)?;
                let i = self.items.get_mut(&id).unwrap();
                (i.place, i.loose) = (None, true);
                self.open.retain(|o| o.0 .0 != id);
            } else if there.is_err() {
                // Deleted on the host, but the Mac has changed it.
                self.fetch(id, true)?;
                std::fs::File::create_new(self.path(id))?;
                self.items.get_mut(&id).unwrap().loose = true;
            }
        }
        if self.items[&id].place.is_none() {
            let name = self.vacate(parent, names::to_host(&node.name), None, &BTreeSet::new())?;
            std::fs::File::create_new(self.path(parent).join(&name))?;
            let place = Place { parent, name, mac: node.name.clone(), stamp: Stamp::default() };
            self.items.get_mut(&id).unwrap().place = Some(place);
        }

        let path = self.path(id);
        let loose = self.items[&id].loose;
        let old = before.and_then(|b| b.forks());
        for (i, f) in node.forks().unwrap().into_iter().enumerate() {
            let blocks = self.blocks_of(f);
            let same = !loose && old.is_some_and(|o| o[i] == f) && !blocks.iter().any(|&b| self.overlay.has(b));
            let rsrc = i == 1;
            if same || rsrc && f.len == 0 && host::rsrc_len(&path) == 0 {
                continue;
            }
            if loose {
                host::Writer::new(&path, rsrc, 0)?.finish()?; // leave nothing of an older version
            }
            let mut w = host::Writer::new(&path, rsrc, f.len as u64)?;
            // Neighbouring blocks go out together.
            let (mut buffer, mut start) = (vec![], 0);
            for (n, &b) in blocks.iter().enumerate().take(f.len.div_ceil(512) as usize) {
                match self.overlay.get(b) {
                    Some(d) => {
                        if buffer.is_empty() {
                            start = n;
                        }
                        buffer.extend_from_slice(d);
                    }
                    None if !buffer.is_empty() => {
                        w.write(start as u64 * 512, &buffer)?;
                        buffer.clear();
                    }
                    None => {}
                }
                if buffer.len() >= 1 << 20 {
                    w.write(start as u64 * 512, &buffer)?;
                    buffer.clear();
                }
            }
            if !buffer.is_empty() {
                w.write(start as u64 * 512, &buffer)?;
            }
            w.finish()?;
        }
        for f in node.forks().into_iter().flatten() {
            for b in self.blocks_of(f) {
                self.overlay.drop(b);
            }
        }
        let _ = host::set_finder_info(&path, &node.finder);
        let _ = host::set_dates(&path, node.created, node.modified, self.options.utc_offset);
        let stamp = Stamp::of(&path).unwrap_or_default();
        let i = self.items.get_mut(&id).unwrap();
        i.loose = false;
        i.place.as_mut().unwrap().stamp = stamp;
        Ok(())
    }

    /// Copy the Mac's changes to the folder. False if that did not work.
    fn save(&mut self, last: bool) -> bool {
        if self.options.read_only || self.writes == self.synced && !self.failed && !last {
            return true;
        }
        let volume = hfs::parse(&mut |b, out| self.read_blocks(PART + b, out));
        let shown = self.root.display().to_string();
        match volume {
            Ok(v) if v.created != self.created || v.layout != (Layout { blocks: 0, ..self.layout }) => {
                self.say(format!("The Mac erased the disk made from {shown}. The folder itself has not been changed."));
            }
            Ok(v) => {
                self.failed = false;
                self.synced = self.writes;
                self.apply(v, last);
            }
            Err(e) => {
                if last && self.writes != self.synced {
                    self.say(format!("The Mac's last changes could not be saved in {shown}, because {e}."));
                }
                return false;
            }
        }
        !self.failed
    }
}

impl Disk for FolderDisk {
    fn save(&self, out: &mut Vec<u8>) {
        self.save_state(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        self.load_state(from)
    }
    fn blocks(&self) -> u32 {
        PART + self.layout.blocks
    }
    fn read(&mut self, block: u32, out: &mut [u8]) -> io::Result<()> {
        self.read_blocks(block, out)
    }
    fn write(&mut self, block: u32, data: &[u8]) -> io::Result<()> {
        self.writes += 1;
        for (i, d) in data.chunks_exact(512).enumerate() {
            self.overlay.put(block + i as u32, d);
        }
        Ok(())
    }
    fn read_only(&self) -> bool {
        self.options.read_only
    }
    fn sync(&mut self, last: bool) -> Vec<String> {
        // Between two calls without a write the Mac has finished what it did.
        if last || self.checked == self.writes && self.synced != self.writes {
            self.save(last);
        }
        self.checked = self.writes;
        std::mem::take(&mut self.messages)
    }
    fn reload(&mut self) {
        // Keep the disk as it is if something on it is not in the folder.
        if self.save(true) {
            if let Err(e) = self.load() {
                self.say(e);
            }
        }
    }
}

/// Driver descriptor map, partition map and driver.
fn partition_map(volume: u32) -> Vec<(u32, [u8; 512])> {
    in_front_of(volume, DRIVER)
}
/// The same for a volume that is no folder: with the icon of a hard disk.
pub(crate) fn plain_partition_map(volume: u32) -> Vec<(u32, [u8; 512])> {
    const SIDES: u32 = 0x8000_0001;
    let mut icon = [0u32; 64];
    icon[10] = !SIDES;
    icon[11..21].fill(SIDES);
    // A slot, and a light.
    icon[15] |= 0x01ff_fff8;
    (icon[17], icon[18]) = (SIDES | 0x3000_0000, SIDES | 0x3000_0000);
    icon[21] = !SIDES;
    // Feet, and the mask.
    icon[22] = 0x1c00_0038;
    for i in 0..32 {
        icon[32 + i] = if (11..21).contains(&i) { !0 } else { icon[i] };
    }
    let mut code = DRIVER.to_vec();
    // The first lines of icon.inc that are not empty, 6 from its start.
    let folder = [0x0f, 0xfc, 0, 0, 0x08, 0x04, 0, 0];
    let at = code.windows(8).position(|w| w == folder).expect("in icon.inc") - 24;
    for (to, line) in code[at..].chunks_exact_mut(4).zip(icon) {
        to.copy_from_slice(&line.to_be_bytes());
    }
    in_front_of(volume, &code)
}
fn in_front_of(volume: u32, code: &[u8]) -> Vec<(u32, [u8; 512])> {
    let driver = code.len() as u32;
    let mut ddm = [0; 512];
    ddm[..4].copy_from_slice(&[b'E', b'R', 2, 0]);
    ddm[4..8].copy_from_slice(&(PART + volume).to_be_bytes());
    (ddm[9], ddm[11], ddm[17]) = (1, 1, 1);
    ddm[18..22].copy_from_slice(&DRIVER_AT.to_be_bytes());
    ddm[22..26].copy_from_slice(&((driver / 512) << 16 | 1).to_be_bytes());

    let mut sum = 0u16;
    for &b in code {
        sum = sum.wrapping_add(b as u16).rotate_left(1);
    }
    let sum = if sum == 0 { 0xffff } else { sum as u32 };
    let parts: [(&str, &str, u32, u32); 3] = [
        ("Apple", "Apple_partition_map", 1, DRIVER_AT - 1),
        ("Macintosh", "Apple_Driver", DRIVER_AT, PART - DRIVER_AT),
        ("MacOS", "Apple_HFS", PART, volume),
    ];
    let mut out = vec![(0, ddm)];
    for (i, (name, kind, start, count)) in parts.into_iter().enumerate() {
        let mut b = [0; 512];
        let mut put = |at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_be_bytes());
        put(0, 0x504d_0000);
        put(4, parts.len() as u32);
        put(8, start);
        put(12, count);
        put(84, count);
        put(88, 0x37);
        if i == 1 {
            put(88, 0x7f);
            put(96, driver);
            put(116, sum);
            b[120..125].copy_from_slice(b"68000");
        }
        b[16..16 + name.len()].copy_from_slice(name.as_bytes());
        b[48..48 + kind.len()].copy_from_slice(kind.as_bytes());
        out.push((i as u32 + 1, b));
    }
    for (i, b) in code.chunks_exact(512).enumerate() {
        out.push((DRIVER_AT + i as u32, b.try_into().unwrap()));
    }
    out
}

#[cfg(test)]
mod tests;
