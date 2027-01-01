//! What a saved state keeps of a folder disk: the disk as the Mac sees it, but
//! not the files that are still as they were in the folder.
//!
//! The folder itself does not go back in time. Files that have changed since then
//! are treated like files that change while the Mac runs: nothing in the folder
//! gets lost, and the Mac sees it as it is once the disk is mounted again.

use super::hfs::{Body, Fork, Layout, Node};
use super::{FolderDisk, Item, Overlay, Place, Stamp};
use fridge_cpu::state;
use fridge_cpu::state::{Loaded, Reader, State, Unfit};

state!(Layout { blocks, first, unit, count });
state!(Fork { len, extents });
state!(Place { parent, name, mac, stamp });

impl State for Item {
    fn save(&self, out: &mut Vec<u8>) {
        let Node { id, parent, name, created, modified, finder, body } = &self.node;
        id.save(out);
        parent.save(out);
        name.save(out);
        created.save(out);
        modified.save(out);
        finder.save(out);
        match body {
            Body::Dir => false.save(out),
            Body::File { locked, data, rsrc } => {
                true.save(out);
                locked.save(out);
                data.save(out);
                rsrc.save(out);
            }
        }
        self.place.save(out);
        self.loose.save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let n = &mut self.node;
        n.id.load(from)?;
        n.parent.load(from)?;
        n.name.load(from)?;
        n.created.load(from)?;
        n.modified.load(from)?;
        n.finder.load(from)?;
        let mut file = false;
        file.load(from)?;
        n.body = if file {
            let (mut locked, mut data, mut rsrc) = (false, Fork::default(), Fork::default());
            locked.load(from)?;
            data.load(from)?;
            rsrc.load(from)?;
            Body::File { locked, data, rsrc }
        } else {
            Body::Dir
        };
        self.place.load(from)?;
        self.loose.load(from)
    }
}
impl State for Overlay {
    fn save(&self, out: &mut Vec<u8>) {
        let mut all: Vec<_> = self.0.iter().collect();
        all.sort_by_key(|c| c.0);
        all.len().save(out);
        for (at, (valid, data)) in all {
            at.save(out);
            valid.save(out);
            data.save(out);
        }
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        self.0.clear();
        let mut n = 0usize;
        n.load(from)?;
        for _ in 0..n {
            let (mut at, mut valid, mut data) = (0u32, 0u64, Box::new([0; 64 * 512]));
            at.load(from)?;
            valid.load(from)?;
            data.load(from)?;
            self.0.insert(at, (valid, data));
        }
        Ok(())
    }
}

impl FolderDisk {
    pub(super) fn save_state(&self, out: &mut Vec<u8>) {
        self.layout.save(out);
        self.created.save(out);
        self.items.len().save(out);
        self.items.values().for_each(|i| i.save(out));
        self.overlay.save(out);
        (self.writes, self.checked, self.synced, self.failed).save(out);
    }
    pub(super) fn load_state(&mut self, from: &mut Reader) -> Loaded {
        self.layout.load(from)?;
        self.created.load(from)?;
        let mut n = 0usize;
        n.load(from)?;
        self.items.clear();
        for _ in 0..n {
            let node =
                Node { id: 0, parent: 0, name: vec![], created: 0, modified: 0, finder: [0; 32], body: Body::Dir };
            let mut i = Item { node, place: None, loose: false };
            i.load(from)?;
            self.items.insert(i.node.id, i);
        }
        if !self.items.contains_key(&super::ROOT) || self.layout.unit == 0 {
            return Err(Unfit);
        }
        self.overlay.load(from)?;
        let mut counts = (0, 0, 0, false);
        counts.load(from)?;
        (self.writes, self.checked, self.synced, self.failed) = counts;
        self.open.clear();
        self.map();

        let other = |i: &&Item| {
            let Some(p) = i.place.as_ref().filter(|_| !i.node.is_dir()) else { return false };
            Stamp::of(&self.path(i.node.id)).ok() != Some(p.stamp)
        };
        let changed: Vec<u32> = self.items.values().filter(other).map(|i| i.node.id).collect();
        if let Some(first) = changed.first().map(|&id| self.path(id)) {
            let rest = if changed.len() > 1 { format!(" and {} more", changed.len() - 1) } else { String::new() };
            self.say(format!(
                "Changed in the folder since this state was saved: {}{rest}. A folder does not go back in time. \
                 Drag the disk to the Mac's Trash to see it as it is now.",
                first.display()
            ));
        }
        Ok(())
    }
}
