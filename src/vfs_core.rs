// SPDX-License-Identifier: GPL-3.0-only
//! # VFS core — pure namespace logic
//!
//! A tiny in-memory filesystem tree.  No allocator, no hardware: nodes live
//! in a caller-owned fixed array, so the same source compiles into the kernel
//! and the host test suite.  Authority is not a side channel: every open
//! carries a `u64` grant and the file's own mask is checked at access time —
//! the same attenuation rule the rest of Malus uses.
//!
//! Paths are byte slices.  `resolve` keeps the original absolute-only rule;
//! `resolve_from` adds a base directory so a process cwd can resolve relative
//! paths.  `..` is honoured within the tree but can never climb above root.
//! A component longer than MAX_NAME is refused rather than truncated (no
//! silent surprises).

use core::sync::atomic::{AtomicU64, Ordering};

pub const MAX_NODES: usize = 64;
pub const MAX_NAME: usize = 32;
pub const MAX_DATA: usize = 256;

pub const READ: u64 = 1 << 0;
pub const WRITE: u64 = 1 << 1;
pub const EXEC: u64 = 1 << 2;
pub const ALL: u64 = READ | WRITE | EXEC;

pub const ROOT: u32 = 0;
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Dir = 0,
    File = 1,
}

#[derive(Clone, Copy)]
pub struct Node {
    pub name: [u8; MAX_NAME],
    pub name_len: u8,
    pub kind: Kind,
    pub parent: u32,
    pub mask: u64,       // authority required to use this node
    pub data: [u8; MAX_DATA],
    pub data_len: u16,
    pub used: bool,
}

impl Node {
    const fn empty() -> Self {
        Self {
            name: [0; MAX_NAME], name_len: 0, kind: Kind::Dir, parent: NONE,
            mask: ALL, data: [0; MAX_DATA], data_len: 0, used: false,
        }
    }

    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.data_len as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Full,
    NotFound,
    NotDir,
    IsDir,
    BadName,
    Denied,
    Overflow,
}

pub struct Vfs {
    pub nodes: [Node; MAX_NODES],
    count: usize,
    opens: AtomicU64,
    denials: AtomicU64,
}

impl Vfs {
    pub const fn new() -> Self {
        let mut v = Self {
            nodes: [Node::empty(); MAX_NODES],
            count: 0, opens: AtomicU64::new(0), denials: AtomicU64::new(0),
        };
        // Root is always slot 0, self-parent, world-readable.
        v.nodes[0].used = true;
        v.nodes[0].name_len = 1;
        v.nodes[0].name[0] = b'/';
        v.nodes[0].kind = Kind::Dir;
        v.nodes[0].parent = ROOT;
        v.nodes[0].mask = ALL;
        v.count = 1;
        v
    }

    pub fn len(&self) -> usize { self.count }
    pub fn opens(&self) -> u64 { self.opens.load(Ordering::Relaxed) }
    pub fn denials(&self) -> u64 { self.denials.load(Ordering::Relaxed) }

    fn find_child(&self, parent: u32, name: &[u8]) -> Option<u32> {
        if parent as usize >= MAX_NODES { return None; }
        for i in 0..MAX_NODES {
            let n = &self.nodes[i];
            if n.used && n.parent == parent && n.name() == name {
                return Some(i as u32);
            }
        }
        None
    }

    fn alloc(&mut self) -> Option<u32> {
        if self.count >= MAX_NODES { return None; }
        for i in 1..MAX_NODES {
            if !self.nodes[i].used {
                self.nodes[i].used = true;
                self.count += 1;
                return Some(i as u32);
            }
        }
        None
    }

    fn set_name(node: &mut Node, name: &[u8]) -> Result<(), Error> {
        if name.is_empty() || name.len() > MAX_NAME || name.contains(&b'/') {
            return Err(Error::BadName);
        }
        node.name_len = name.len() as u8;
        node.name[..name.len()].copy_from_slice(name);
        Ok(())
    }

    /// Create a file or directory under `parent`, requiring WRITE on parent.
    pub fn create(&mut self, parent: u32, name: &[u8], kind: Kind,
                  mask: u64, grant: u64) -> Result<u32, Error> {
        let p = self.nodes.get(parent as usize).ok_or(Error::NotFound)?;
        if !p.used || p.kind != Kind::Dir { return Err(Error::NotDir); }
        if grant & p.mask & WRITE == 0 {
            self.denials.fetch_add(1, Ordering::Relaxed);
            return Err(Error::Denied);
        }
        if name.is_empty() || name.len() > MAX_NAME || name.contains(&b'/') {
            return Err(Error::BadName);
        }
        if self.find_child(parent, name).is_some() { return Err(Error::NotFound); }
        let slot = self.alloc().ok_or(Error::Full)?;
        let node = &mut self.nodes[slot as usize];
        node.kind = kind;
        node.parent = parent;
        node.mask = mask;
        node.data_len = 0;
        Self::set_name(node, name)?;
        Ok(slot)
    }

    /// Write bytes into a file.  Requires WRITE on the file itself.
    pub fn write(&mut self, id: u32, bytes: &[u8], grant: u64) -> Result<(), Error> {
        let n = self.nodes.get_mut(id as usize).ok_or(Error::NotFound)?;
        if !n.used || n.kind != Kind::File { return Err(Error::IsDir); }
        if grant & n.mask & WRITE == 0 {
            self.denials.fetch_add(1, Ordering::Relaxed);
            return Err(Error::Denied);
        }
        if bytes.len() > MAX_DATA { return Err(Error::Overflow); }
        n.data[..bytes.len()].copy_from_slice(bytes);
        n.data_len = bytes.len() as u16;
        Ok(())
    }

    /// Check authority to read a file without moving bytes.
    pub fn may_read(&self, id: u32, grant: u64) -> Result<(), Error> {
        let n = self.nodes.get(id as usize).ok_or(Error::NotFound)?;
        if !n.used || n.kind != Kind::File { return Err(Error::IsDir); }
        if grant & n.mask & READ == 0 {
            self.denials.fetch_add(1, Ordering::Relaxed);
            return Err(Error::Denied);
        }
        Ok(())
    }

    /// Read a file.  Requires READ on the file itself.
    pub fn read(&self, id: u32, out: &mut [u8], grant: u64) -> Result<usize, Error> {
        let n = self.nodes.get(id as usize).ok_or(Error::NotFound)?;
        if !n.used || n.kind != Kind::File { return Err(Error::IsDir); }
        if grant & n.mask & READ == 0 {
            self.denials.fetch_add(1, Ordering::Relaxed);
            return Err(Error::Denied);
        }
        let src = n.bytes();
        if out.len() < src.len() { return Err(Error::Overflow); }
        out[..src.len()].copy_from_slice(src);
        Ok(src.len())
    }

    /// Resolve an absolute path.  `.` and `..` are handled; `..` at root
    /// stays at root.  Requires EXEC (traverse) on every directory entered,
    /// which is what stops a caller from walking a tree it cannot see.
    pub fn resolve(&self, path: &[u8], grant: u64) -> Result<u32, Error> {
        self.resolve_from(ROOT, path, grant)
    }

    /// Resolve a path relative to `base`.  Absolute paths ignore `base` and
    /// start at ROOT, which is what makes `cd /etc` and `cd subdir` share one
    /// code path.  Traversal checks are identical to `resolve`: entering a
    /// directory always needs EXEC, and `..` never climbs above root.
    /// `base` must be a live directory node, otherwise `BadName`.
    pub fn resolve_from(&self, base: u32, path: &[u8], grant: u64) -> Result<u32, Error> {
        let base_node = self.nodes.get(base as usize).ok_or(Error::BadName)?;
        if !base_node.used || base_node.kind != Kind::Dir { return Err(Error::BadName); }
        let (mut cur, rest) = if path.first() == Some(&b'/') {
            (ROOT, &path[1..])
        } else {
            (base, path)
        };
        let mut iter = rest.split(|b| *b == b'/').filter(|s| !s.is_empty());
        while let Some(comp) = iter.next() {
            let n = &self.nodes[cur as usize];
            if n.kind != Kind::Dir || grant & n.mask & EXEC == 0 {
                self.denials.fetch_add(1, Ordering::Relaxed);
                return Err(Error::Denied);
            }
            cur = if comp == b"." {
                cur
            } else if comp == b".." {
                self.nodes[cur as usize].parent
            } else {
                self.find_child(cur, comp).ok_or(Error::NotFound)?
            };
        }
        self.opens.fetch_add(1, Ordering::Relaxed);
        Ok(cur)
    }

    /// Render a node's absolute path into `out` (e.g. `/etc/passwd`).  Used by
    /// `getcwd` so the shell can show a real cwd instead of a hardcoded prompt.
    /// Returns the byte length; `Overflow` if the buffer is too small.
    pub fn path_of(&self, id: u32, out: &mut [u8]) -> Result<usize, Error> {
        if id as usize >= MAX_NODES || !self.nodes[id as usize].used {
            return Err(Error::NotFound);
        }
        let mut comps: [[u8; MAX_NAME]; 16] = [[0; MAX_NAME]; 16];
        let mut lens = [0usize; 16];
        let mut n = 0;
        let mut cur = id;
        while cur != ROOT && n < comps.len() {
            let node = &self.nodes[cur as usize];
            lens[n] = node.name().len();
            comps[n][..lens[n]].copy_from_slice(node.name());
            n += 1;
            cur = node.parent;
        }
        if out.is_empty() { return Err(Error::Overflow); }
        let mut at = 0;
        out[at] = b'/'; at += 1; // root slash
        for i in (0..n).rev() {
            if at + lens[i] + 1 > out.len() { return Err(Error::Overflow); }
            out[at..at + lens[i]].copy_from_slice(&comps[i][..lens[i]]);
            at += lens[i];
            if i > 0 { out[at] = b'/'; at += 1; }
        }
        Ok(at)
    }

    /// Number of children of a directory — the basis for `readdir`.
    pub fn child_count(&self, dir: u32) -> usize {
        if dir as usize >= MAX_NODES { return 0; }
        self.nodes[..MAX_NODES].iter()
            .filter(|n| n.used && n.parent == dir).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vfs {
        let mut v = Vfs::new();
        let dir = v.create(ROOT, b"etc", Kind::Dir, ALL, ALL).unwrap();
        v.create(dir, b"passwd", Kind::File, READ | WRITE, ALL).unwrap();
        v.create(dir, b"shadow", Kind::File, READ | WRITE, ALL).unwrap();
        v
    }

    #[test]
    fn root_always_resolves() {
        let v = Vfs::new();
        assert_eq!(v.resolve(b"/", ALL).unwrap(), ROOT);
        assert_eq!(v.resolve(b"/..", ALL).unwrap(), ROOT);
        assert_eq!(v.resolve(b"/./", ALL).unwrap(), ROOT);
    }

    #[test]
    fn create_and_resolve_nested_path() {
        let v = fixture();
        let p = v.resolve(b"/etc/passwd", ALL).unwrap();
        assert_eq!(v.nodes[p as usize].name(), b"passwd");
        assert_eq!(v.nodes[p as usize].bytes(), b"");
    }

    #[test]
    fn write_then_read_roundtrip() {
        let mut v = fixture();
        let id = v.resolve(b"/etc/passwd", ALL).unwrap();
        assert!(v.write(id, b"root:x:0:0", ALL).is_ok());
        let mut out = [0u8; 32];
        let n = v.read(id, &mut out, ALL).unwrap();
        assert_eq!(&out[..n], b"root:x:0:0");
    }

    #[test]
    fn grant_attenuation_is_enforced() {
        let mut v = fixture();
        let id = v.resolve(b"/etc/passwd", ALL).unwrap();
        // A caller whose grant lacks WRITE must be refused on a writable file.
        assert_eq!(v.write(id, b"x", READ), Err(Error::Denied));
        assert_eq!(v.denials(), 1);
        // Traversal needs EXEC; a READ-only grant cannot even reach the file.
        assert_eq!(v.resolve(b"/etc/shadow", READ), Err(Error::Denied));
    }

    #[test]
    fn traversal_requires_exec() {
        let v = fixture();
        // Drops the EXEC bit: cannot walk through /etc even though the file
        // itself is world readable.
        assert_eq!(v.resolve(b"/etc/passwd", READ | WRITE), Err(Error::Denied));
    }

    #[test]
    fn bad_names_and_overflow_rejected() {
        let mut v = fixture();
        assert_eq!(v.create(ROOT, b"a/b", Kind::File, ALL, ALL), Err(Error::BadName));
        assert_eq!(v.create(ROOT, b"", Kind::File, ALL, ALL), Err(Error::BadName));
        let id = v.resolve(b"/etc/passwd", ALL).unwrap();
        assert_eq!(v.write(id, &[7u8; MAX_DATA + 1], ALL), Err(Error::Overflow));
    }

    #[test]
    fn relative_paths_resolve_from_base() {
        let v = fixture();
        let etc = v.resolve(b"/etc", ALL).unwrap();
        // relative single component, dot, and dotdot climbing toward root
        assert_eq!(v.resolve_from(etc, b"passwd", ALL).unwrap(),
                   v.resolve(b"/etc/passwd", ALL).unwrap());
        assert_eq!(v.resolve_from(etc, b"./passwd", ALL).unwrap(),
                   v.resolve(b"/etc/passwd", ALL).unwrap());
        assert_eq!(v.resolve_from(etc, b"..", ALL).unwrap(), ROOT);
        assert_eq!(v.resolve_from(etc, b"../etc/passwd", ALL).unwrap(),
                   v.resolve(b"/etc/passwd", ALL).unwrap());
    }

    #[test]
    fn absolute_path_ignores_base() {
        let v = fixture();
        let etc = v.resolve(b"/etc", ALL).unwrap();
        assert_eq!(v.resolve_from(etc, b"/etc/shadow", ALL).unwrap(),
                   v.resolve(b"/etc/shadow", ALL).unwrap());
    }

    #[test]
    fn dotdot_at_root_stays_at_root() {
        let v = fixture();
        let etc = v.resolve(b"/etc", ALL).unwrap();
        assert_eq!(v.resolve_from(etc, b"../../../../..", ALL).unwrap(), ROOT);
    }

    #[test]
    fn invalid_base_is_refused() {
        let v = fixture();
        let file = v.resolve(b"/etc/passwd", ALL).unwrap();
        assert_eq!(v.resolve_from(file, b"x", ALL), Err(Error::BadName));
        assert_eq!(v.resolve_from(NONE, b"x", ALL), Err(Error::BadName));
    }

    #[test]
    fn path_of_renders_absolute_path() {
        let v = fixture();
        let mut out = [0u8; 64];
        let n = v.path_of(ROOT, &mut out).unwrap();
        assert_eq!(&out[..n], b"/");
        let passwd = v.resolve(b"/etc/passwd", ALL).unwrap();
        let n = v.path_of(passwd, &mut out).unwrap();
        assert_eq!(&out[..n], b"/etc/passwd");
        let tiny = &mut out[..4];
        assert_eq!(v.path_of(passwd, tiny), Err(Error::Overflow));
    }

    #[test]
    fn capacity_is_bounded() {
        let mut v = Vfs::new();
        for i in 0..(MAX_NODES - 1) {
            let name = [b'f', (i / 10) as u8 + b'0', (i % 10) as u8 + b'0'];
            assert!(v.create(ROOT, &name, Kind::File, ALL, ALL).is_ok(), "at {}", i);
        }
        assert_eq!(v.create(ROOT, b"overflow", Kind::File, ALL, ALL), Err(Error::Full));
    }
}
