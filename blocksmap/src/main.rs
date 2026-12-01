use anyhow::{bail, Result};
use blocksmap::db::Database;
use blocksmap::render::{write_bmp, write_png, Image, Options};
use blocksmap::walk::{scan, BlockMap};
use clap::Parser;
use std::path::PathBuf;
use std::time::Instant;

/// Draws a map of the blocks of an IRIS / Caché database: one colour per global.
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Database file (IRIS.DAT / CACHE.DAT) or the directory that contains it.
    database: PathBuf,
    /// Directory for BlocksMap.png (and BlocksMap.bmp).
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Pixels per block edge.
    #[arg(long, default_value_t = 1)]
    cell_size: u32,
    /// Gap between blocks in pixels (rounded up to even).
    #[arg(long, default_value_t = 0)]
    cell_space: u32,
    /// Lighten the unused part of each block.
    #[arg(long)]
    show_fill: bool,
    /// Also write BlocksMap.bmp.
    #[arg(long)]
    bmp: bool,
    /// Do not write PNG.
    #[arg(long)]
    no_png: bool,
    /// Print blocks per global and a space summary. Draws nothing unless -o or --bmp is given.
    #[arg(long)]
    stats: bool,
    /// Write `block|global|fill` for every mapped block to this file instead of drawing.
    #[arg(long, value_name = "FILE")]
    dump: Option<PathBuf>,
}

/// Summary of how the blocks are used: owned by globals, system blocks, and free.
fn print_space(db: &Database, map: &BlockMap) {
    let bs = db.block_size;
    let (mut owned, mut system, mut free) = (0u64, 0u64, 0u64);
    let mut slack = 0u64; // unused bytes inside blocks that belong to a global
    for n in 1..=db.blocks {
        if map.get(n).is_some() {
            owned += 1;
            if db.block_type(n) != 24 {
                slack += (bs - db.used_bytes(n)) as u64;
            }
        } else if n == 1 || matches!(db.block_type(n), 9 | 16) {
            system += 1;
        } else {
            free += 1;
        }
    }
    let total = db.blocks as u64;
    let mib = |blocks: u64| blocks * bs as u64 / (1 << 20);
    let pct = |v: u64| 100.0 * v as f64 / total.max(1) as f64;
    println!();
    println!("{owned:>10}  blocks in globals ({} MiB, {:.1}%)", mib(owned), pct(owned));
    println!("{system:>10}  system blocks: label, allocation map, catalog ({} MiB)", mib(system));
    println!("{free:>10}  free blocks ({} MiB, {:.1}%)", mib(free), pct(free));
    println!("{total:>10}  total ({} MiB)", mib(total));
    println!(
        "{:>10}  MiB unused inside blocks of globals ({:.1}% of their size)",
        slack >> 20,
        100.0 * slack as f64 / (owned.max(1) * bs as u64) as f64
    );
}

fn main() -> Result<()> {
    let args = Args::parse();
    let t = Instant::now();
    let db = Database::open(&args.database)?;
    let map = scan(&db);
    eprintln!(
        "{} blocks, {} globals, {} blocks mapped, scanned in {:.2?}",
        db.blocks,
        map.globals.len(),
        map.mapped_blocks(),
        t.elapsed()
    );
    for w in &map.warnings {
        eprintln!("warning: {w}");
    }

    if args.stats {
        let counts = map.counts();
        let mut rows: Vec<_> = map.globals.iter().zip(counts).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        for (g, c) in rows {
            println!("{c:>10}  {g}");
        }
        print_space(&db, &map);
    }

    if let Some(path) = &args.dump {
        use std::io::Write;
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        for n in 1..=db.blocks {
            if let Some((g, fill)) = map.get(n) {
                writeln!(f, "{n}|{}|{fill}", map.globals[g as usize])?;
            }
        }
        return Ok(());
    }

    // `--stats` alone is the fast path: scan, print, no image.
    if args.stats && args.output.is_none() && !args.bmp {
        return Ok(());
    }
    let output = args.output.unwrap_or_else(|| PathBuf::from("."));
    if !output.is_dir() {
        bail!("output directory {} does not exist", output.display());
    }
    let mut img = Image::new(
        &map,
        Options {
            cell_size: args.cell_size,
            cell_space: args.cell_space,
            show_fill: args.show_fill,
        },
    );
    if !args.no_png {
        let p = output.join("BlocksMap.png");
        write_png(&mut img, &p)?;
        eprintln!("wrote {} ({}x{})", p.display(), img.width(), img.height());
    }
    if args.bmp {
        let p = output.join("BlocksMap.bmp");
        write_bmp(&mut img, &p)?;
        eprintln!("wrote {}", p.display());
    }
    eprintln!("total {:.2?}", t.elapsed());
    Ok(())
}
