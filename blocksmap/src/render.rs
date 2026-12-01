//! Draws the block map. Pixel for pixel this follows `Blocks.BlocksMap.DrawMap`: blocks are laid
//! out row by row on a square grid, every global gets its own colour, free space stays white.

use crate::walk::BlockMap;
use anyhow::Result;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Pixels per block edge.
    pub cell_size: u32,
    /// Gap between blocks, rounded up to an even number.
    pub cell_space: u32,
    /// Lighten the unused lower part of every block.
    pub show_fill: bool,
}

const GRID: [u8; 3] = [222, 222, 222];
const EMPTY: [u8; 3] = [255, 255, 255];

pub struct Image<'a> {
    map: &'a BlockMap,
    opts: Options,
    side: u32,
    /// Size of one cell including the gap.
    step: u32,
    padding: u32,
    palette: Vec<[u8; 3]>,
    /// Cache of the colours of one block row.
    cached_row: u32,
    row_colors: Vec<([u8; 3], Option<u8>)>,
}

impl<'a> Image<'a> {
    pub fn new(map: &'a BlockMap, mut opts: Options) -> Self {
        opts.cell_size = opts.cell_size.max(1);
        opts.cell_space = opts.cell_space.div_ceil(2) * 2;
        let side = (map.blocks as f64).sqrt().ceil() as u32;
        let step = opts.cell_size + opts.cell_space;
        let padding = if opts.cell_space > 0 {
            opts.cell_space / 2
        } else {
            0
        };
        Image {
            map,
            opts,
            side,
            step,
            padding,
            palette: palette(map.globals.len()),
            cached_row: 0,
            row_colors: Vec::new(),
        }
    }

    pub fn width(&self) -> u32 {
        self.side * self.step
    }

    pub fn height(&self) -> u32 {
        self.width()
    }

    fn load_block_row(&mut self, by: u32) {
        if self.cached_row == by {
            return;
        }
        self.cached_row = by;
        self.row_colors.clear();
        for bx in 1..=self.side {
            let n = (by - 1) as u64 * self.side as u64 + bx as u64;
            let c = if n <= self.map.blocks as u64 {
                self.map.get(n as u32)
            } else {
                None
            };
            self.row_colors.push(match c {
                Some((g, fill)) => (self.palette[g as usize], Some(fill)),
                None => (EMPTY, None),
            });
        }
    }

    /// Renders pixel row `y` (1-based, top to bottom) as RGB bytes into `out`.
    pub fn row(&mut self, y: u32, out: &mut Vec<u8>) {
        let step = self.step;
        let padding = self.padding;
        let by = (y - 1) / step + 1;
        self.load_block_row(by);
        out.clear();
        let ym = y % step;
        let row_gap = padding > 0 && (y <= padding || ym <= padding);
        for (i, &(color, fill)) in self.row_colors.iter().enumerate() {
            let x0 = i as u32 * step;
            for dx in 1..=step {
                let x = x0 + dx;
                let gap = padding > 0 && (row_gap || x <= padding || x % step <= padding);
                let px = if gap {
                    GRID
                } else if let Some(fill) = fill {
                    self.fill_shade(color, fill, ym)
                } else {
                    color
                };
                out.extend_from_slice(&px);
            }
        }
    }

    fn fill_shade(&self, c: [u8; 3], fill: u8, ym: u32) -> [u8; 3] {
        if !self.opts.show_fill {
            return c;
        }
        // ceil(fill / 100 * cell_size) + 1, in exact integer arithmetic.
        let fill_size = ((fill as u32 * self.opts.cell_size).div_ceil(100) + 1).max(1);
        if ym > fill_size {
            // 50% blend with white, truncated.
            c.map(|v| ((255 + v as u32) / 2) as u8)
        } else {
            c
        }
    }
}

/// Colour of global number `i` (1-based) out of `count`, as computed by `initColors`.
pub fn palette(count: usize) -> Vec<[u8; 3]> {
    (1..=count).map(|i| color(i as u64, count as u64)).collect()
}

/// Decimal number as ObjectScript's `$DECIMAL` arithmetic does it: a signed 64-bit mantissa with a
/// power-of-ten exponent. Digits that do not fit are rounded away, also when two operands are
/// aligned for `+`/`-` (so `1.0 - 2/3` ends up with one digit less than `2/3`). Plain floats or
/// exact fractions give colours that are off by one at some boundaries, e.g. at one third.
#[derive(Clone, Copy)]
struct Dec {
    m: i128,
    /// value = m / 10^e
    e: u32,
}

const MANTISSA_MAX: i128 = i64::MAX as i128;

/// Divides by 10^k rounding half away from zero, in a single step.
fn round_div(m: i128, k: u32) -> i128 {
    let p = 10i128.pow(k);
    let (q, r) = (m / p, m % p);
    if 2 * r.abs() >= p {
        q + m.signum()
    } else {
        q
    }
}

/// Smallest number of decimal digits to drop so that `m` fits into the mantissa.
fn excess_digits(m: i128) -> u32 {
    let mut k = 0;
    while round_div(m, k).abs() > MANTISSA_MAX {
        k += 1;
    }
    k
}

impl Dec {
    fn int(v: i128) -> Dec {
        Dec { m: v, e: 0 }
    }

    fn tenths(v: i128) -> Dec {
        Dec { m: v, e: 1 }
    }

    /// Drops digits until the mantissa fits into 63 bits.
    fn fit(self) -> Dec {
        let k = excess_digits(self.m);
        Dec {
            m: round_div(self.m, k),
            e: self.e - k,
        }
    }

    fn div(a: i128, b: i128) -> Dec {
        // As many digits as fit into the mantissa, rounded once.
        (0..=24u32)
            .rev()
            .map(|e| Dec {
                m: (2 * a * 10i128.pow(e) + b) / (2 * b),
                e,
            })
            .find(|d| d.m <= MANTISSA_MAX)
            .unwrap()
    }

    fn sub(self, o: Dec) -> Dec {
        let mut e = self.e.max(o.e);
        let (mut a, mut b) = (self.m * 10i128.pow(e - self.e), o.m * 10i128.pow(e - o.e));
        let k = excess_digits(a).max(excess_digits(b));
        if k > 0 {
            (a, b, e) = (round_div(a, k), round_div(b, k), e - k);
        }
        Dec { m: a - b, e }.fit()
    }

    fn mul(self, k: i128) -> Dec {
        Dec {
            m: self.m * k,
            e: self.e,
        }
        .fit()
    }

    fn ge(self, o: Dec) -> bool {
        let e = self.e.max(o.e);
        self.m * 10i128.pow(e - self.e) >= o.m * 10i128.pow(e - o.e)
    }

    fn floor(self) -> i128 {
        self.m.div_euclid(10i128.pow(self.e))
    }
}

fn color(i: u64, max: u64) -> [u8; 3] {
    let ksi = Dec::div(i as i128, max as i128);
    let one = Dec::int(1);
    let (half, three, eight, one_three) = (
        Dec::tenths(5),
        Dec::tenths(3),
        Dec::tenths(8),
        Dec::tenths(13),
    );
    let (red, blue) = if !ksi.ge(half) {
        (ksi.mul(2), half.sub(ksi).mul(2))
    } else {
        (one.sub(ksi).mul(2), ksi.sub(half).mul(2))
    };
    let green = if ksi.ge(three) && !ksi.ge(eight) {
        ksi.sub(three).mul(2)
    } else if !ksi.ge(three) {
        three.sub(ksi).mul(2)
    } else {
        one_three.sub(ksi).mul(2)
    };
    let f = |d: Dec| d.mul(255).floor().clamp(0, 255) as u8;
    [f(red), f(green), f(blue)]
}

pub fn write_png(img: &mut Image, path: &Path) -> Result<()> {
    let file = BufWriter::new(File::create(path)?);
    let mut enc = png::Encoder::new(file, img.width(), img.height());
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Default);
    let mut writer = enc.write_header()?;
    let mut stream = writer.stream_writer()?;
    let mut row = Vec::new();
    for y in 1..=img.height() {
        img.row(y, &mut row);
        // Same picture as the legacy BMP -> PNG conversion: the generator's "red" shows up as blue.
        for px in row.chunks_exact_mut(3) {
            px.swap(0, 2);
        }
        stream.write_all(&row)?;
    }
    stream.finish()?;
    Ok(())
}

pub fn write_bmp(img: &mut Image, path: &Path) -> Result<()> {
    let (w, h) = (img.width(), img.height());
    let pad = (4 - (w * 3) % 4) % 4;
    // The legacy generator stores the size without the row padding; keep the files identical.
    let size = 54 + w as u64 * 3 * h as u64;
    let mut f = BufWriter::new(File::create(path)?);
    f.write_all(b"BM")?;
    f.write_all(&(size as u32).to_le_bytes())?;
    f.write_all(&[0; 4])?;
    f.write_all(&54u32.to_le_bytes())?;
    f.write_all(&40u32.to_le_bytes())?;
    f.write_all(&w.to_le_bytes())?;
    f.write_all(&h.to_le_bytes())?;
    f.write_all(&1u16.to_le_bytes())?;
    f.write_all(&24u16.to_le_bytes())?;
    f.write_all(&[0; 24])?;
    let mut row = Vec::new();
    // BMP rows are stored bottom-up. The legacy generator writes the channels as R, G, B although
    // the format says B, G, R, so viewers (and ImageMagick) show red and blue swapped. `row` returns
    // the colours as the legacy code computed them, which is exactly what is written here.
    for y in (1..=h).rev() {
        img.row(y, &mut row);
        f.write_all(&row)?;
        f.write_all(&vec![0u8; pad as usize])?;
    }
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values produced by `Blocks.BlocksMap.initColors` on IRIS 2026.1. The `$DECIMAL` rounding makes
    /// some of them differ by one from exact arithmetic (rows marked with `*`).
    #[test]
    fn palette_matches_iris() {
        assert_eq!(palette(1), [[0, 153, 255]]);
        assert_eq!(palette(2), [[255, 102, 0], [0, 153, 255]]);
        let p3 = palette(3);
        assert_eq!(p3[0], [170, 16, 85]); // *
        assert_eq!(p3[1], [169, 187, 85]); // *
        assert_eq!(palette(51)[8], [89, 63, 165]); // *
        assert_eq!(palette(15)[6], [237, 85, 16]); // *
    }

    #[test]
    fn grid_and_cell_layout() {
        let map = crate::walk::BlockMap::empty(4);
        let mut img = Image::new(
            &map,
            Options {
                cell_size: 2,
                cell_space: 1,
                show_fill: false,
            },
        );
        // 2 x 2 blocks, step = 2 + 2 (gap rounded up to even)
        assert_eq!((img.width(), img.height()), (8, 8));
        let mut row = Vec::new();
        img.row(1, &mut row); // first pixel row is all gap
        assert!(row.chunks(3).all(|p| p == GRID));
        img.row(2, &mut row);
        assert_eq!(&row[..3], GRID); // left gap
        assert_eq!(&row[3..6], EMPTY); // cell content
    }
}
