//! Space and fragmentation statistics computed from a scanned database.

use crate::db::{btype, Database};
use crate::walk::BlockMap;

/// A right link counts as sequential when it leads forward by at most this many blocks. Strictly
/// "the next block" is too harsh: pointer blocks and other globals' blocks are interleaved even in
/// a freshly loaded global, and a few blocks apart still reads as one sequential run.
pub const NEAR_BLOCKS: u32 = 16;

/// Packing target used for the "reclaimable by compaction" estimate.
pub const PACK_TARGET_PERCENT: u64 = 90;

#[derive(Default, Clone)]
pub struct GlobalStats {
    pub blocks: u64,
    /// Bytes in use (headers included) in blocks that are not big strings.
    pub used: u64,
    /// Blocks that are not big strings; big strings are always full.
    pub packable: u64,
    /// Right links between data blocks, and how many do not lead forward to a nearby block.
    pub links: u64,
    pub jumps: u64,
    /// Sum of the distances of those jumps, in blocks.
    pub jump_distance: u64,
}

impl GlobalStats {
    pub fn bytes(&self, bs: usize) -> u64 {
        self.blocks * bs as u64
    }

    /// Average fill of the blocks that are not big strings, in percent.
    pub fn fill(&self, bs: usize) -> f64 {
        100.0 * self.used as f64 / (self.packable.max(1) * bs as u64) as f64
    }

    /// Share of data-block links that do not lead to a nearby block further on, in percent.
    pub fn fragmentation(&self) -> f64 {
        100.0 * self.jumps as f64 / self.links.max(1) as f64
    }

    pub fn average_jump(&self) -> f64 {
        self.jump_distance as f64 / self.jumps.max(1) as f64
    }

    /// Blocks that compaction to [`PACK_TARGET_PERCENT`] fill could release.
    pub fn reclaimable_blocks(&self, bs: usize) -> u64 {
        let needed = (self.used * 100).div_ceil(bs as u64 * PACK_TARGET_PERCENT);
        self.packable.saturating_sub(needed)
    }
}

pub struct Stats {
    pub block_size: usize,
    pub globals: Vec<GlobalStats>,
    pub owned: u64,
    pub system: u64,
    pub free: u64,
    /// Free blocks after the last used block: the file could shrink by this much.
    pub trailing_free: u64,
    /// Bytes not in use inside blocks of globals (big strings excluded).
    pub slack: u64,
    /// Number of non-big-string blocks per fill decile (0-9%, 10-19%, ... 100%).
    pub fill_histogram: [u64; 11],
}

pub fn compute(db: &Database, map: &BlockMap) -> Stats {
    let bs = db.block_size;
    let mut s = Stats {
        block_size: bs,
        globals: vec![GlobalStats::default(); map.globals.len()],
        owned: 0,
        system: 0,
        free: 0,
        trailing_free: 0,
        slack: 0,
        fill_histogram: [0; 11],
    };
    let mut trailing = 0;
    for n in 1..=db.blocks {
        let t = db.block_type(n);
        match map.get(n) {
            Some((g, fill)) => {
                trailing = 0;
                s.owned += 1;
                let gs = &mut s.globals[g as usize];
                gs.blocks += 1;
                if t != btype::BIG_STRING {
                    let used = db.used_bytes(n);
                    gs.used += used as u64;
                    gs.packable += 1;
                    s.slack += (bs - used) as u64;
                    s.fill_histogram[(fill as usize / 10).min(10)] += 1;
                }
                let link = db.link(n);
                if t == btype::DATA && link != 0 {
                    gs.links += 1;
                    if link <= n || link - n > NEAR_BLOCKS {
                        gs.jumps += 1;
                        gs.jump_distance += (link as i64 - n as i64).unsigned_abs();
                    }
                }
            }
            None if n == 1 || matches!(t, btype::CATALOG | btype::MAP) => {
                trailing = 0;
                s.system += 1;
            }
            None => {
                s.free += 1;
                trailing += 1;
            }
        }
    }
    s.trailing_free = trailing;
    s
}

impl Stats {
    pub fn reclaimable_blocks(&self) -> u64 {
        self.globals
            .iter()
            .map(|g| g.reclaimable_blocks(self.block_size))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_figures() {
        let g = GlobalStats {
            blocks: 12,
            packable: 10,
            used: 10 * 4096, // half full
            links: 8,
            jumps: 2,
            jump_distance: 300,
        };
        assert_eq!(g.fill(8192), 50.0);
        assert_eq!(g.fragmentation(), 25.0);
        assert_eq!(g.average_jump(), 150.0);
        // 40960 bytes at 90% of 8192 need 6 blocks, so 4 of the 10 can go
        assert_eq!(g.reclaimable_blocks(8192), 4);
    }
}
