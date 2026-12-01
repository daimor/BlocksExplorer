//! Read-only access to an IRIS / Caché database file (`IRIS.DAT`, `CACHE.DAT`).
//!
//! See `docs/DATABASE_FORMAT.md` for the on-disk layout this module relies on.

use anyhow::{bail, Context, Result};
use memmap2::Mmap;
use std::fs::File;
use std::path::Path;

/// The default block size; the real one is read from the label (`Database::block_size`).
pub const BLOCK_SIZE: usize = 8192;
/// Every block starts with a 28-byte header.
pub const HEADER_LEN: usize = 28;
/// Offset of the total block count inside the label block (block 1).
const LABEL_BLOCKS_OFFSET: usize = 0x458;
/// Offset of the block size code in the label: block size = 2048 << code (2 = 8 KB, 3 = 16 KB, ...).
const LABEL_SIZE_CODE_OFFSET: usize = 0x44c;

/// Block type byte (offset 4 in the block header).
pub mod btype {
    pub const PTR_LARGE: u8 = 2;
    pub const PTR_LOW: u8 = 6;
    pub const DATA: u8 = 8;
    pub const CATALOG: u8 = 9;
    pub const MAP: u8 = 16;
    pub const BIG_STRING: u8 = 24;
    pub const PTR_TOP: u8 = 66;
    pub const PTR_BOTH: u8 = 70;

    pub fn is_pointer(t: u8) -> bool {
        matches!(t, PTR_LARGE | PTR_LOW | PTR_TOP | PTR_BOTH)
    }
}

pub fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

enum Data {
    Mapped(Mmap),
    Owned(Vec<u8>),
}

impl Data {
    fn bytes(&self) -> &[u8] {
        match self {
            Data::Mapped(m) => m,
            Data::Owned(v) => v,
        }
    }
}

pub struct Database {
    data: Data,
    /// Bytes per block: 8192 unless the label says otherwise.
    pub block_size: usize,
    /// Number of blocks (block numbers are 1-based, like in IRIS).
    pub blocks: u32,
    types: Vec<u8>,
    links: Vec<u32>,
    /// True when some other block's right link points at this block.
    linked: Vec<bool>,
}

impl Database {
    /// Opens a database file, or a database directory containing `IRIS.DAT` / `CACHE.DAT`.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, &mut |_, _| {})
    }

    /// Like [`open`](Self::open), reporting how many blocks have been indexed so far.
    pub fn open_with(path: &Path, progress: &mut dyn FnMut(u64, u64)) -> Result<Self> {
        let path = if path.is_dir() {
            ["IRIS.DAT", "CACHE.DAT"]
                .iter()
                .map(|n| path.join(n))
                .find(|p| p.exists())
                .with_context(|| format!("no IRIS.DAT or CACHE.DAT in {}", path.display()))?
        } else {
            path.to_path_buf()
        };
        let file = File::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
        // SAFETY: the file is only read; a concurrent writer can at worst yield an inconsistent map.
        let mmap = unsafe { Mmap::map(&file)? };
        Self::from_data(Data::Mapped(mmap), progress)
            .with_context(|| format!("{} is not a usable database", path.display()))
    }

    /// Builds a database from the bytes of a database file.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::from_data(Data::Owned(bytes), &mut |_, _| {})
    }

    fn from_data(data: Data, progress: &mut dyn FnMut(u64, u64)) -> Result<Self> {
        let mmap = data.bytes();
        if mmap.len() < BLOCK_SIZE * 4 {
            bail!("file is too small to be a database");
        }
        let code = u32le(mmap, LABEL_SIZE_CODE_OFFSET);
        if code > 5 {
            bail!("unknown block size code {code} in the label");
        }
        let block_size = 2048usize << code;
        if mmap.len() < block_size * 4 {
            bail!("file is too small for {block_size}-byte blocks");
        }
        let file_blocks = (mmap.len() / block_size) as u32;
        let label = u32le(mmap, LABEL_BLOCKS_OFFSET);
        // The label holds the logical size; a truncated copy may have fewer blocks on disk.
        let blocks = if label >= 4 && label <= file_blocks {
            label
        } else {
            file_blocks
        };

        let n = blocks as usize;
        let mut types = vec![0u8; n + 1];
        let mut links = vec![0u32; n + 1];
        let mut linked = vec![false; n + 1];
        for i in 1..=n {
            if i & 0x3ffff == 0 {
                progress(i as u64, n as u64);
            }
            let o = (i - 1) * block_size;
            let t = mmap[o + 4];
            types[i] = t;
            if btype::is_pointer(t) || matches!(t, btype::DATA | btype::CATALOG | btype::BIG_STRING)
            {
                let l = u32le(mmap, o + 8);
                links[i] = l;
                if l >= 1 && l <= blocks {
                    linked[l as usize] = true;
                }
            }
        }
        Ok(Database {
            data,
            block_size,
            blocks,
            types,
            links,
            linked,
        })
    }

    pub fn block(&self, n: u32) -> &[u8] {
        let o = (n as usize - 1) * self.block_size;
        &self.data.bytes()[o..o + self.block_size]
    }

    pub fn valid(&self, n: u32) -> bool {
        n >= 1 && n <= self.blocks
    }

    pub fn block_type(&self, n: u32) -> u8 {
        self.types[n as usize]
    }

    /// Right link (next block on the same level), 0 when none.
    pub fn link(&self, n: u32) -> u32 {
        self.links[n as usize]
    }

    pub fn is_linked_to(&self, n: u32) -> bool {
        self.linked[n as usize]
    }

    /// Used bytes of a block, i.e. header + payload, as stored in the first dword plus the header.
    pub fn used_bytes(&self, n: u32) -> usize {
        (u32le(self.block(n), 0) as usize + HEADER_LEN).min(self.block_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(code: u32, size: usize, blocks: usize) -> Vec<u8> {
        let mut v = vec![0u8; blocks * size];
        v[0x44c..0x450].copy_from_slice(&code.to_le_bytes());
        v[0x458..0x45c].copy_from_slice(&(blocks as u32).to_le_bytes());
        v
    }

    #[test]
    fn block_size_comes_from_the_label() {
        for (code, size) in [(2, 8192), (3, 16384), (4, 32768), (5, 65536)] {
            let db = Database::from_bytes(image(code, size, 8)).unwrap();
            assert_eq!((db.block_size, db.blocks), (size, 8));
            assert_eq!(db.block(2).len(), size);
        }
    }

    #[test]
    fn rejects_unknown_block_size_code() {
        assert!(Database::from_bytes(image(9, 8192, 8)).is_err());
    }
}
