//! Walks the block trees of every global and records which global owns each block.
//!
//! The result mirrors `Blocks.BlocksMap.GenerateMap`, but is computed from the raw database
//! file instead of a running instance. The decoding rules are documented in
//! `docs/DATABASE_FORMAT.md`; in short:
//!
//! * the global catalog (block 3) lists every global and the root block of its tree;
//! * every level of a tree is a chain of blocks connected by right links, so a whole level is
//!   enumerated by following links from its first block;
//! * only the first block of each level has to be located through a pointer node, and that
//!   pointer is only partially stored in some nodes (see [`first_child`]);
//! * big strings are referenced from flagged data nodes.

use crate::db::{btype, u32le, Database, HEADER_LEN};
use std::collections::HashMap;

/// The catalog lives in block 3 (IRIS numbering, i.e. the third block of the file).
const CATALOG_BLOCK: u32 = 3;

pub struct BlockMap {
    pub blocks: u32,
    /// Global names in order of first appearance; the palette is indexed by this order.
    pub globals: Vec<String>,
    /// `owner[n - 1]` is the 1-based index into `globals`, or 0 for blocks outside any tree.
    owner: Vec<u32>,
    /// `fill[n - 1]` is how full the block is, in percent.
    fill: Vec<u8>,
    /// Things that looked inconsistent while scanning (corruption, or a live database).
    pub warnings: Vec<String>,
}

impl BlockMap {
    /// A map of `blocks` blocks that belong to no global.
    pub fn empty(blocks: u32) -> Self {
        BlockMap {
            blocks,
            globals: Vec::new(),
            owner: vec![0; blocks as usize],
            fill: vec![0; blocks as usize],
            warnings: Vec::new(),
        }
    }

    /// Returns `(zero-based global index, fill percent)` for a block, if it belongs to a global.
    pub fn get(&self, block: u32) -> Option<(u32, u8)> {
        let o = *self.owner.get(block as usize - 1)?;
        if o == 0 {
            None
        } else {
            Some((o - 1, self.fill[block as usize - 1]))
        }
    }

    pub fn mapped_blocks(&self) -> usize {
        self.owner.iter().filter(|&&o| o != 0).count()
    }

    /// `(cell, fill)` pairs per global, in `globals` order, where each cell covers `group` blocks
    /// (cell `c` is blocks `(c-1)*group+1 ..= c*group`). With `group == 1` a cell is a block.
    ///
    /// A cell goes to the global that owns most of its blocks (the lower index on a tie). Its fill is
    /// the average over all blocks of the cell, free ones counting as empty. Cells without any
    /// block of a global are left out.
    pub fn grouped(&self, group: u32) -> Vec<Vec<(u32, u8)>> {
        let group = group.max(1);
        let mut out: Vec<Vec<(u32, u8)>> = vec![Vec::new(); self.globals.len()];
        if group == 1 {
            for n in 1..=self.blocks {
                if let Some((g, fill)) = self.get(n) {
                    out[g as usize].push((n, fill));
                }
            }
            return out;
        }
        // (global, blocks) of the current cell; a handful of entries at most in practice.
        let mut tally: Vec<(u32, u32)> = Vec::new();
        let mut fill_sum = 0u64;
        for n in 1..=self.blocks {
            if let Some((g, fill)) = self.get(n) {
                fill_sum += fill as u64;
                match tally.iter_mut().find(|t| t.0 == g) {
                    Some(t) => t.1 += 1,
                    None => tally.push((g, 1)),
                }
            }
            if (n - 1) % group == group - 1 || n == self.blocks {
                if let Some(&(g, _)) = tally.iter().max_by_key(|t| (t.1, std::cmp::Reverse(t.0))) {
                    out[g as usize].push(((n - 1) / group + 1, (fill_sum / group as u64) as u8));
                }
                tally.clear();
                fill_sum = 0;
            }
        }
        out
    }

    /// Number of blocks per global, in `globals` order.
    pub fn counts(&self) -> Vec<u64> {
        let mut c = vec![0u64; self.globals.len()];
        for &o in &self.owner {
            if o != 0 {
                c[o as usize - 1] += 1;
            }
        }
        c
    }
}

#[derive(Clone, Copy)]
struct Node {
    pos: usize,
    len: usize,
    pad: usize,
    h: u32,
}

impl Node {
    /// Pointer nodes use a compact form unless bit 31 is set; data and catalog nodes always
    /// use the wide form where bit 31 means something else.
    fn compact(&self, block_type: u8) -> bool {
        btype::is_pointer(block_type) && self.h >> 31 == 0
    }

    fn key_len(&self, block_type: u8) -> usize {
        if self.compact(block_type) {
            ((self.h >> 12) & 0x3f) as usize
        } else {
            ((self.h >> 22) & 0x1ff) as usize
        }
    }

    /// Characters shared with the previous key (prefix compression).
    fn shared(&self) -> usize {
        ((self.h >> 13) & 0x1ff) as usize
    }

    fn key<'a>(&self, b: &'a [u8], block_type: u8) -> &'a [u8] {
        let s = (self.pos + 4).min(b.len());
        let e = (s + self.key_len(block_type))
            .min(self.pos + self.len)
            .min(b.len());
        &b[s..e.max(s)]
    }
}

/// Iterates over the nodes stored in a block.
fn nodes(b: &[u8]) -> impl Iterator<Item = Node> + '_ {
    let t = b[4];
    let end = (u32le(b, 0) as usize + HEADER_LEN).min(b.len());
    let mut pos = HEADER_LEN;
    std::iter::from_fn(move || {
        if pos + 8 > end {
            return None;
        }
        let h = u32le(b, pos);
        let lp = if btype::is_pointer(t) && h >> 31 == 0 {
            h & 0x3f
        } else {
            h & 0x1fff
        } as usize;
        let len = lp & !3;
        if len < 8 || pos + len > end {
            return None;
        }
        let n = Node {
            pos,
            len,
            pad: lp & 3,
            h,
        };
        pos += len;
        Some(n)
    })
}

struct Scanner<'a, 'p> {
    db: &'a Database,
    /// Blocks claimed so far, for progress reports.
    claimed: u64,
    progress: &'p mut dyn FnMut(u64, u64),
    owner: Vec<u32>,
    fill: Vec<u8>,
    globals: Vec<String>,
    index: HashMap<Vec<u8>, u32>,
    warnings: Vec<String>,
}

pub fn scan(db: &Database) -> BlockMap {
    scan_with(db, &mut |_, _| {})
}

/// Like [`scan`], calling `progress(blocks claimed, total blocks)` now and then.
pub fn scan_with(db: &Database, progress: &mut dyn FnMut(u64, u64)) -> BlockMap {
    let n = db.blocks as usize;
    let mut s = Scanner {
        db,
        claimed: 0,
        progress,
        owner: vec![0; n],
        fill: vec![0; n],
        globals: Vec::new(),
        index: HashMap::new(),
        warnings: Vec::new(),
    };
    s.catalog();
    BlockMap {
        blocks: db.blocks,
        globals: s.globals,
        owner: s.owner,
        fill: s.fill,
        warnings: s.warnings,
    }
}

impl<'a, 'p> Scanner<'a, 'p> {
    fn catalog(&mut self) {
        let db = self.db;
        let mut i = CATALOG_BLOCK;
        let mut hops = 0;
        while db.valid(i) && db.block_type(i) == btype::CATALOG && hops < 1_000_000 {
            let b = db.block(i);
            let mut prev: Vec<u8> = Vec::new();
            for node in nodes(b) {
                let key = node.key(b, btype::CATALOG);
                let mut name = prev[..node.shared().min(prev.len())].to_vec();
                name.extend_from_slice(key);
                prev = name.clone();
                let root = u32le(b, node.pos + node.len - 4);
                if db.valid(root) {
                    self.global(&name, root);
                }
            }
            i = db.link(i);
            hops += 1;
        }
    }

    fn global_index(&mut self, name: &[u8]) -> u32 {
        if let Some(&i) = self.index.get(name) {
            return i;
        }
        self.globals
            .push(String::from_utf8_lossy(name).into_owned());
        let i = self.globals.len() as u32;
        self.index.insert(name.to_vec(), i);
        i
    }

    /// Claims a block for a global, unless it is already owned.
    fn claim(&mut self, block: u32, name: &[u8], fill: Option<u8>) -> bool {
        let idx = block as usize - 1;
        if self.owner[idx] != 0 {
            return false;
        }
        let g = self.global_index(name);
        self.claimed += 1;
        if self.claimed & 0x3ffff == 0 {
            (self.progress)(self.claimed, self.db.blocks as u64);
        }
        self.owner[idx] = g;
        self.fill[idx] = fill.unwrap_or_else(|| {
            // Round half up, like `$justify(x, 0, 0)` does.
            {
                let bs = self.db.block_size;
                ((self.db.used_bytes(block) * 100 + bs / 2) / bs) as u8
            }
        });
        true
    }

    /// Scans one global: all levels of its tree, starting at the root block.
    fn global(&mut self, name: &[u8], root: u32) {
        let db = self.db;
        let mut head = root;
        loop {
            // Every block of this level, connected by right links.
            let mut level = Vec::new();
            let mut i = head;
            while db.valid(i) && self.owner[i as usize - 1] == 0 {
                if !self.claim(i, name, None) {
                    break;
                }
                level.push(i);
                i = db.link(i);
            }
            let Some(&first) = level.first() else { return };
            let t = db.block_type(first);
            if t == btype::DATA {
                for &b in &level {
                    self.big_strings(b, name);
                }
                return;
            }
            if !btype::is_pointer(t) {
                return;
            }
            match self.first_child(first) {
                Some(c) => head = c,
                None => {
                    self.warnings.push(format!(
                        "global {}: cannot locate the first child of block {first}",
                        String::from_utf8_lossy(name)
                    ));
                    return;
                }
            }
        }
    }

    /// Big strings are stored in their own blocks, listed by a flagged data node whose value
    /// starts with tag 6, followed by the string length and the block numbers.
    fn big_strings(&mut self, block: u32, name: &[u8]) {
        let b = self.db.block(block);
        for node in nodes(b) {
            if node.h >> 31 == 0 {
                continue;
            }
            let value = node.pos + 4 + node.key_len(btype::DATA) + node.pad;
            let Some(value_len) = (node.pos + node.len).checked_sub(value + 1) else {
                continue;
            };
            if value_len < 8 || b[value] != 6 {
                continue;
            }
            for k in 0..(value_len - 4) / 4 {
                let x = u32le(b, value + 1 + 4 + 4 * k);
                if self.db.valid(x) {
                    self.claim(x, name, Some(100));
                }
            }
        }
    }

    /// Finds the first child of a pointer block (the block that starts the next level down).
    ///
    /// Wide pointer nodes store the whole pointer in their last bytes. Compact nodes only keep
    /// the low 12 bits, so the candidates `low + k * 4096` are filtered: the right type, not the
    /// target of any right link (it starts a level), and a first key that matches the node's key.
    fn first_child(&self, block: u32) -> Option<u32> {
        let db = self.db;
        let b = db.block(block);
        let t = b[4];
        let node = nodes(b).next()?;
        if node.h >> 31 == 1 {
            let tail = node.len.checked_sub(4 + node.key_len(t) + node.pad)?;
            if tail == 0 || tail > 4 {
                return None;
            }
            let mut v = [0u8; 4];
            v[..tail].copy_from_slice(&b[node.pos + node.len - tail..node.pos + node.len]);
            let p = u32::from_le_bytes(v);
            return db.valid(p).then_some(p);
        }

        let low = (node.h >> 18) & 0xfff;
        let key = node.key(b, t);
        let wants = |c: u8| match t {
            btype::PTR_LOW | btype::PTR_BOTH => c == btype::DATA,
            _ => matches!(
                c,
                btype::DATA | btype::PTR_LOW | btype::PTR_BOTH | btype::PTR_TOP | btype::PTR_LARGE
            ),
        };
        let mut c = if low == 0 { 4096 } else { low };
        let mut fallback = None;
        while c <= db.blocks {
            if wants(db.block_type(c)) && !db.is_linked_to(c) && self.owner[c as usize - 1] == 0 {
                let cb = db.block(c);
                let first_key = nodes(cb).next().map(|n| n.key(cb, cb[4]));
                if let Some(ck) = first_key {
                    let m = key.len().min(ck.len());
                    if m > 0 && key[..m] == ck[..m] {
                        return Some(c);
                    }
                }
                fallback.get_or_insert(c);
            }
            c += 4096;
        }
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BS: usize = crate::db::BLOCK_SIZE;

    /// A database image with `n` blocks; block numbers are 1-based as in IRIS.
    struct Image(Vec<u8>);

    impl Image {
        fn new(n: usize) -> Self {
            let mut v = vec![0u8; n * BS];
            v[0x44c..0x450].copy_from_slice(&2u32.to_le_bytes());
            v[0x458..0x45c].copy_from_slice(&(n as u32).to_le_bytes());
            Image(v)
        }

        fn block(&mut self, n: usize, ty: u8, link: u32, nodes: &[Vec<u8>]) {
            let o = (n - 1) * BS;
            let used: usize = nodes.iter().map(|n| n.len()).sum();
            self.0[o..o + 4].copy_from_slice(&(used as u32).to_le_bytes());
            self.0[o + 4] = ty;
            self.0[o + 5] = 5;
            self.0[o + 8..o + 12].copy_from_slice(&link.to_le_bytes());
            let mut p = o + HEADER_LEN;
            for n in nodes {
                self.0[p..p + n.len()].copy_from_slice(n);
                p += n.len();
            }
        }

        fn scan(self) -> BlockMap {
            scan(&Database::from_bytes(self.0).unwrap())
        }
    }

    /// Wide node: `[flag|sub|ccc|lp]` header, key, padding, trailer. Length is rounded to 4.
    fn wide(flag: u32, ccc: u32, key: &[u8], trailer: &[u8]) -> Vec<u8> {
        let raw = 4 + key.len() + trailer.len();
        let len = raw.div_ceil(4) * 4;
        let pad = len - raw;
        let h = flag << 31 | (key.len() as u32) << 22 | ccc << 13 | (len + pad) as u32;
        let mut n = h.to_le_bytes().to_vec();
        n.extend_from_slice(key);
        n.resize(4 + key.len() + pad, 0);
        n.extend_from_slice(trailer);
        n
    }

    /// Compact pointer node holding only the low 12 bits of the child.
    fn compact(low: u32, key: &[u8]) -> Vec<u8> {
        let raw = 4 + key.len();
        let len = (raw.div_ceil(4) * 4).max(8);
        let pad = len - raw;
        let h = low << 18 | (key.len() as u32) << 12 | (len + pad) as u32;
        let mut n = h.to_le_bytes().to_vec();
        n.extend_from_slice(key);
        n.resize(len, 0);
        n
    }

    fn catalog(entries: &[(&str, u32)]) -> Vec<Vec<u8>> {
        // Names are stored without prefix compression (ccc = 0) to keep the fixture simple.
        entries
            .iter()
            .map(|(name, root)| wide(0, 0, name.as_bytes(), &root.to_le_bytes()))
            .collect()
    }

    #[test]
    fn grouping_picks_the_dominant_global_and_averages_fill() {
        let mut m = BlockMap::empty(10);
        m.globals = vec!["a".into(), "b".into()];
        // cell 1 = blocks 1-4: a, a, b, free -> a (2 of 3); cell 2 = 5-8: b only; cell 3 = 9-10: free
        for (n, o, f) in [(1, 1, 80), (2, 1, 40), (3, 2, 100), (5, 2, 60), (8, 2, 20)] {
            m.owner[n - 1] = o;
            m.fill[n - 1] = f;
        }
        let g = m.grouped(4);
        assert_eq!(g[0], vec![(1, 55)]); // (80 + 40 + 100) / 4
        assert_eq!(g[1], vec![(2, 20)]); // (60 + 20) / 4
        assert_eq!(m.grouped(1)[1], vec![(3, 100), (5, 60), (8, 20)]);
    }

    #[test]
    fn follows_right_links_across_a_data_level() {
        let mut img = Image::new(12);
        img.block(3, btype::CATALOG, 0, &catalog(&[("A", 5), ("B", 9)]));
        img.block(5, btype::DATA, 6, &[wide(0, 0, b"k1", b"v")]);
        img.block(6, btype::DATA, 7, &[wide(0, 0, b"k2", b"v")]);
        img.block(7, btype::DATA, 0, &[wide(0, 0, b"k3", b"v")]);
        img.block(9, btype::DATA, 0, &[wide(0, 0, b"k1", b"v")]);
        let m = img.scan();
        assert_eq!(m.globals, ["A", "B"]);
        for b in [5, 6, 7] {
            assert_eq!(m.get(b).map(|x| x.0), Some(0), "block {b}");
        }
        assert_eq!(m.get(9).map(|x| x.0), Some(1));
        assert_eq!(m.get(4), None);
        assert_eq!(m.mapped_blocks(), 4);
    }

    #[test]
    fn fill_rounds_half_up() {
        let mut img = Image::new(8);
        img.block(3, btype::CATALOG, 0, &catalog(&[("A", 5)]));
        // 28 + 4100 = 4128 bytes -> 50.39 %; make 62.5 % exactly: 5120 bytes used.
        let node = wide(0, 0, b"k", &vec![0u8; 5120 - HEADER_LEN - 8]);
        assert_eq!(node.len() + HEADER_LEN, 5120);
        img.block(5, btype::DATA, 0, &[node]);
        assert_eq!(img.scan().get(5), Some((0, 63)));
    }

    #[test]
    fn wide_pointer_node_holds_the_whole_child() {
        let mut img = Image::new(70_000_u32 as usize / 8);
        img.block(3, btype::CATALOG, 0, &catalog(&[("G", 4)]));
        img.block(4, btype::PTR_BOTH, 0, &[wide(1, 0, b"a", &[0x34, 0x12])]);
        img.block(0x1234, btype::DATA, 0, &[wide(0, 0, b"a", b"v")]);
        let m = img.scan();
        assert_eq!(m.get(0x1234).map(|x| x.0), Some(0));
        assert!(m.warnings.is_empty());
    }

    #[test]
    fn compact_pointer_is_resolved_with_key_and_link_checks() {
        // Four blocks share low bits 0x010; only the last one is unlinked and has the right key.
        let mut img = Image::new(16_400);
        img.block(3, btype::CATALOG, 0, &catalog(&[("G", 4)]));
        img.block(4, btype::PTR_BOTH, 0, &[compact(0x010, b"key")]);
        let want = 0x010 + 3 * 4096;
        img.block(
            0x010,
            btype::DATA,
            0x010 + 4096,
            &[wide(0, 0, b"zzz", b"v")],
        );
        img.block(0x010 + 4096, btype::DATA, 0, &[wide(0, 0, b"zzz", b"v")]);
        img.block(
            0x010 + 2 * 4096,
            btype::DATA,
            0,
            &[wide(0, 0, b"other", b"v")],
        );
        img.block(want, btype::DATA, 0, &[wide(0, 0, b"key", b"v")]);
        let m = img.scan();
        assert_eq!(m.get(want as u32).map(|x| x.0), Some(0));
        assert_eq!(m.get(0x010 + 2 * 4096), None);
    }

    #[test]
    fn big_string_blocks_belong_to_the_global() {
        let mut img = Image::new(12);
        img.block(3, btype::CATALOG, 0, &catalog(&[("G", 5)]));
        // value: tag 6, length, two block numbers
        let mut v = vec![6u8];
        v.extend_from_slice(&20_000u32.to_le_bytes());
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&9u32.to_le_bytes());
        img.block(5, btype::DATA, 0, &[wide(1, 0, b"k", &v)]);
        img.block(8, btype::BIG_STRING, 9, &[]);
        img.block(9, btype::BIG_STRING, 0, &[]);
        let m = img.scan();
        assert_eq!(m.get(8), Some((0, 100)));
        assert_eq!(m.get(9), Some((0, 100)));
    }

    #[test]
    fn catalog_names_are_prefix_compressed() {
        let mut img = Image::new(12);
        let nodes = vec![
            wide(0, 0, b"Ens.Config", &5u32.to_le_bytes()),
            wide(0, 4, b"Alert", &6u32.to_le_bytes()), // "Ens." + "Alert"
        ];
        img.block(3, btype::CATALOG, 0, &nodes);
        img.block(5, btype::DATA, 0, &[wide(0, 0, b"k", b"v")]);
        img.block(6, btype::DATA, 0, &[wide(0, 0, b"k", b"v")]);
        assert_eq!(img.scan().globals, ["Ens.Config", "Ens.Alert"]);
    }

    #[test]
    fn corrupt_pointers_do_not_panic_or_loop() {
        let mut img = Image::new(12);
        img.block(3, btype::CATALOG, 0, &catalog(&[("A", 5), ("B", 99_999)]));
        img.block(5, btype::DATA, 5, &[wide(0, 0, b"k", b"v")]); // links to itself
        let m = img.scan();
        assert_eq!(m.mapped_blocks(), 1);
    }
}
