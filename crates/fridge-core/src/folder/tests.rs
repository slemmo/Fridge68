use super::*;
use std::fs;

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let d = std::env::temp_dir().join(format!("fridge68-folder-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        for (f, text) in files {
            fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            fs::write(d.join(f), text).unwrap();
        }
        Self(d)
    }
    fn disk(&self) -> FolderDisk {
        FolderDisk::open(&self.0, Options::default()).unwrap()
    }
    /// All files with their contents, and empty folders. Hidden ones left out.
    fn list(&self) -> Vec<String> {
        let mut out = vec![];
        let mut todo = vec![self.0.clone()];
        while let Some(d) = todo.pop() {
            let mut empty = d != self.0;
            for e in fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()) {
                empty = false;
                if e.is_dir() {
                    todo.push(e);
                } else if !e.file_name().unwrap().to_str().unwrap().starts_with('.') {
                    let name = e.strip_prefix(&self.0).unwrap().to_str().unwrap().to_string();
                    out.push(format!("{name}={}", fs::read_to_string(&e).unwrap()));
                }
            }
            if empty {
                out.push(format!("{}/", d.strip_prefix(&self.0).unwrap().display()));
            }
        }
        out.sort();
        out
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Nodes = BTreeMap<u32, Node>;
type Contents = HashMap<(u32, bool), Vec<u8>>;

fn volume(d: &mut FolderDisk) -> hfs::Volume {
    hfs::parse(&mut |b, out| d.read_blocks(PART + b, out)).unwrap()
}
fn contents(d: &mut FolderDisk, nodes: &Nodes) -> Contents {
    let mut all = HashMap::new();
    for n in nodes.values() {
        for (i, f) in n.forks().into_iter().flatten().enumerate() {
            let mut data = vec![];
            for b in d.blocks_of(f) {
                let mut block = [0; 512];
                d.read(b, &mut block).unwrap();
                data.extend(block);
            }
            data.truncate(f.len as usize);
            all.insert((n.id, i == 1), data);
        }
    }
    all
}
/// Play the Mac: change files and folders, and write the whole disk anew with
/// everything in another place.
fn mac(d: &mut FolderDisk, edit: impl FnOnce(&mut Nodes, &mut Contents)) -> Vec<String> {
    let mut nodes = volume(d).nodes;
    let mut data = contents(d, &nodes);
    edit(&mut nodes, &mut data);
    for n in nodes.values_mut() {
        if let Body::File { data: a, rsrc: b, .. } = &mut n.body {
            a.len = data.get(&(n.id, false)).map_or(0, |d| d.len() as u32);
            b.len = data.get(&(n.id, true)).map_or(0, |d| d.len() as u32);
        }
    }
    let mut list: Vec<Node> = nodes.into_values().collect();
    list[1..].reverse();
    let (_, blocks) = hfs::build(&mut list, 1000).unwrap();
    for (b, block) in blocks {
        d.write(PART + b, &block).unwrap();
    }
    for n in &list {
        for (i, f) in n.forks().into_iter().flatten().enumerate() {
            let data = data.get(&(n.id, i == 1)).cloned().unwrap_or_default();
            for (b, part) in d.blocks_of(f).into_iter().zip(data.chunks(512)) {
                let mut block = [0; 512];
                block[..part.len()].copy_from_slice(part);
                d.write(b, &block).unwrap();
            }
        }
    }
    let mut messages = d.sync(false);
    messages.extend(d.sync(false));
    // Whatever moved to the folder must look the same to the Mac.
    let now = volume(d).nodes;
    assert_eq!(contents(d, &now), data);
    messages
}
fn id(nodes: &Nodes, name: &str) -> u32 {
    nodes.values().find(|n| n.name == name.as_bytes()).unwrap_or_else(|| panic!("no {name}")).id
}
fn add(nodes: &mut Nodes, data: &mut Contents, parent: u32, name: &str, text: Option<&str>) -> u32 {
    let id = nodes.keys().last().unwrap().max(&500) + 1;
    let body = match text {
        None => Body::Dir,
        Some(t) => {
            data.insert((id, false), t.into());
            data.insert((id, true), vec![]);
            Body::File { locked: false, data: Default::default(), rsrc: Default::default() }
        }
    };
    let name = name.as_bytes().to_vec();
    nodes.insert(id, Node { id, parent, name, created: 3_000_000_000, modified: 3_000_000_000, finder: [0; 32], body });
    id
}
const NONE: &[&str] = &[];

#[test]
fn shows_the_folder() {
    let long = "A name that is much too long for an old Mac.txt";
    let f = Folder::new("shows", &[("a", "1"), ("b/c", "2"), (long, "3"), ("Desktop", "4"), (".hidden", "5")]);
    let mut d = f.disk();
    let v = volume(&mut d);
    let names: Vec<String> = v.nodes.values().filter(|n| n.id != ROOT).map(|n| names::text(&n.name)).collect();
    assert_eq!(names.len(), 5);
    for n in ["a", "b", "c", "Desktop#"] {
        assert!(names.contains(&n.to_string()), "{n} in {names:?}");
    }
    let data = contents(&mut d, &v.nodes);
    assert_eq!(data[&(id(&v.nodes, "c"), false)], b"2");
    assert_eq!(mac(&mut d, |_, _| {}), NONE);
    assert_eq!(f.list(), ["A name that is much too long for an old Mac.txt=3", "Desktop=4", "a=1", "b/c=2"]);
}

#[test]
fn copies_changes() {
    let f = Folder::new("changes", &[("a", "1"), ("b/c", "2"), ("b/d/e", "3"), ("gone/x", "4"), ("y", "5")]);
    let mut d = f.disk();
    let m = mac(&mut d, |n, data| {
        data.insert((id(n, "a"), false), b"one".to_vec());
        data.insert((id(n, "a"), true), vec![7; 1000]);
        let new = add(n, data, ROOT, "n/w", None);
        add(n, data, new, "file", Some(&"z".repeat(100_000)));
        let c = id(n, "c");
        (n.get_mut(&c).unwrap().parent, n.get_mut(&c).unwrap().name) = (new, b"C\x8e".to_vec());
        for g in ["gone", "x", "y"] {
            n.remove(&id(n, g));
        }
        data.retain(|k, _| n.contains_key(&k.0));
        let trash = add(n, data, ROOT, "Trash", None);
        add(n, data, trash, "private", Some("p"));
        add(n, data, ROOT, "Desktop DB", Some("p"));
    });
    assert_eq!(m, NONE);
    let z = format!("n:w/file={}", "z".repeat(100_000));
    assert_eq!(f.list(), ["a=one", "b/d/e=3", "n:w/Cé=2", z.as_str()]);
    assert_eq!(host::rsrc_len(&f.0.join("a")), 1000);
    assert!(d.sync(true).is_empty());
    d.reload();
    let v = volume(&mut d);
    assert_eq!(contents(&mut d, &v.nodes)[&(id(&v.nodes, "a"), true)], [7; 1000]);
}

/// Names and places that trade places, and contents that move between files.
#[test]
fn swaps() {
    let f = Folder::new("swaps", &[("a", "1"), ("b", "2"), ("p/q/r", "3"), ("s", "old")]);
    let mut d = f.disk();
    let m = mac(&mut d, |n, data| {
        let (a, b, p, q, s) = (id(n, "a"), id(n, "b"), id(n, "p"), id(n, "q"), id(n, "s"));
        n.get_mut(&a).unwrap().name = b"b".to_vec();
        n.get_mut(&b).unwrap().name = b"a".to_vec();
        n.get_mut(&q).unwrap().parent = ROOT;
        n.get_mut(&p).unwrap().parent = q;
        n.remove(&s);
        data.retain(|k, _| k.0 != s);
        add(n, data, ROOT, "s", Some("new"));
    });
    assert_eq!(m, NONE);
    assert_eq!(f.list(), ["a=2", "b=1", "q/p/", "q/r=3", "s=new"]);
}

#[test]
fn keeps_what_changed_on_the_host() {
    let f = Folder::new("conflict", &[("a.txt", "1"), ("b", "2")]);
    let mut d = f.disk();
    let mut block = [0; 512];
    let v = volume(&mut d);
    let Body::File { data, .. } = &v.nodes[&id(&v.nodes, "a.txt")].body else { panic!() };
    d.read(d.blocks_of(data)[0], &mut block).unwrap();
    fs::write(f.0.join("a.txt"), "host").unwrap();
    fs::write(f.0.join("new"), "host").unwrap();
    let m = mac(&mut d, |n, data| {
        data.insert((id(n, "a.txt"), false), b"mac".to_vec());
        add(n, data, ROOT, "new", Some("mac"));
    });
    assert_eq!(m.len(), 2, "{m:?}");
    assert_eq!(f.list(), ["a (Mac).txt=mac", "a.txt=host", "b=2", "new (Mac)=mac", "new=host"]);
    // From now on the Mac's file is the copy.
    let m = mac(&mut d, |n, data| _ = data.insert((id(n, "a.txt"), false), b"mac 2".to_vec()));
    assert_eq!(m, NONE);
    assert!(f.list().contains(&"a (Mac).txt=mac 2".to_string()));
}

/// Blocks of a file change but the catalog does not mention it.
#[test]
fn waits_when_in_doubt() {
    let f = Folder::new("doubt", &[("a", "1")]);
    let mut d = f.disk();
    let v = volume(&mut d);
    let block = d.blocks_of(v.nodes[&id(&v.nodes, "a")].forks().unwrap()[0])[0];
    d.write(block, &[b'x'; 512]).unwrap();
    d.sync(false);
    d.sync(false);
    assert_eq!(f.list(), ["a=1"]);
    let mut mdb = [0; 512];
    d.read(PART + 2, &mut mdb).unwrap();
    mdb[10] = 0; // still mounted
    d.write(PART + 2, &mdb).unwrap();
    d.sync(true);
    assert_eq!(f.list(), ["a (Mac)=x", "a=1"]);
}

#[test]
fn never_follows_an_erased_or_broken_disk() {
    let f = Folder::new("erased", &[("a", "1")]);
    let mut d = f.disk();
    let mut mdb = [0; 512];
    d.read(PART + 2, &mut mdb).unwrap();
    let good = mdb;
    mdb[5] ^= 1;
    d.write(PART + 2, &mdb).unwrap();
    d.sync(false);
    assert_eq!(d.sync(false).len(), 1);
    d.write(PART + 2, &[0; 512]).unwrap();
    assert_eq!(d.sync(true).len(), 1);
    d.reload();
    d.write(PART + 2, &good).unwrap();
    d.sync(true);
    assert_eq!(f.list(), ["a=1"]);
}

#[test]
fn trash_takes_whole_folders() {
    let f = Folder::new("trash", &[("a/b/c", "1"), ("a/.hidden", "2"), ("d", "3")]);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
    let list = seen.clone();
    let trash: Trash = Box::new(move |p| {
        list.lock().unwrap().push(p.file_name().unwrap().to_owned());
        fs::remove_dir_all(p).map_err(|e| e.to_string())
    });
    let mut d = FolderDisk::open(&f.0, Options { trash: Some(trash), ..Default::default() }).unwrap();
    let m = mac(&mut d, |n, data| {
        for g in ["a", "b", "c"] {
            n.remove(&id(n, g));
        }
        data.retain(|k, _| n.contains_key(&k.0));
    });
    assert_eq!(m, NONE);
    assert_eq!(*seen.lock().unwrap(), ["a"]);
    assert_eq!(f.list(), ["d=3"]);
}

#[test]
fn many_files() {
    let f = Folder::new("many", &[]);
    for i in 0..9000 {
        fs::write(f.0.join(format!("File number {i}")), b"").unwrap();
    }
    let mut d = f.disk();
    let v = volume(&mut d);
    assert_eq!(v.nodes.len(), 9001);
    d.reload();
    assert!(d.sync(true).is_empty());
}

#[test]
fn saved_state() {
    let f = Folder::new("state", &[("a", "one"), ("b", "two"), ("dir/c", "three")]);
    let mut d = f.disk();
    mac(&mut d, |n, data| _ = add(n, data, ROOT, "new", Some("made by the Mac")));
    d.write(PART + d.layout.block(d.layout.count - 1), &[7; 512]).unwrap(); // not synced yet
    let mut state = vec![];
    Disk::save(&d, &mut state);
    let before = f.list();
    let nodes = volume(&mut d).nodes;

    let mut e = f.disk();
    Disk::load(&mut e, &mut Reader(&state)).unwrap();
    assert!(volume(&mut e).nodes == nodes && contents(&mut e, &nodes) == contents(&mut d, &nodes));
    let mut again = vec![];
    Disk::save(&e, &mut again);
    assert!(again == state);
    assert!(e.sync(true).is_empty());
    assert_eq!(f.list(), before);

    // The folder goes on, and the Mac goes back: both versions stay.
    fs::write(f.0.join("a"), "changed").unwrap();
    fs::write(f.0.join("later"), "unknown").unwrap();
    let mut e = f.disk();
    Disk::load(&mut e, &mut Reader(&state)).unwrap();
    let m = e.sync(false);
    assert!(m.len() == 1 && m[0].contains("/a."), "{m:?}");
    mac(&mut e, |n, data| {
        let a = id(n, "a");
        data.insert((a, false), b"by the Mac".to_vec());
        add(n, data, ROOT, "later", Some("mine"));
    });
    let now = f.list();
    for l in ["a=changed", "a (Mac)=by the Mac", "later=unknown", "later (Mac)=mine", "b=two", "dir/c=three"] {
        assert!(now.iter().any(|n| n == l), "{l} is missing in {now:?}");
    }
    assert!(Disk::load(&mut e, &mut Reader(&state[..state.len() / 2])).is_err());
}
