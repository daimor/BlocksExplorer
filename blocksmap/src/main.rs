use anyhow::{bail, Result};
use blocksmap::db::Database;
use blocksmap::render::{write_bmp, write_png, Image, Options};
use blocksmap::stats;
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
    /// With --stats: only list this many globals (largest first).
    #[arg(long, value_name = "N")]
    top: Option<usize>,
    /// Write `block|global|fill` for every mapped block to this file instead of drawing.
    #[arg(long, value_name = "FILE")]
    dump: Option<PathBuf>,
}

fn print_stats(db: &Database, map: &BlockMap, top: Option<usize>) {
    let st = stats::compute(db, map);
    let bs = st.block_size;
    let mib = |bytes: u64| bytes as f64 / (1 << 20) as f64;
    let mut rows: Vec<_> = map.globals.iter().zip(&st.globals).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1.blocks));
    println!(
        "{:>10} {:>10} {:>6} {:>7} {:>9} {:>11}  global",
        "blocks", "MiB", "fill%", "frag%", "avg jump", "reclaim MiB"
    );
    let shown = top.unwrap_or(rows.len());
    for (name, g) in rows.iter().take(shown) {
        println!(
            "{:>10} {:>10.1} {:>6.1} {:>7.1} {:>9.0} {:>11.1}  {name}",
            g.blocks,
            mib(g.bytes(bs)),
            g.fill(bs),
            g.fragmentation(),
            g.average_jump(),
            mib(g.reclaimable_blocks(bs) * bs as u64),
        );
    }
    if shown < rows.len() {
        println!("{:>10}  ... {} more globals (see --top)", "", rows.len() - shown);
    }

    let total = db.blocks as u64;
    let pct = |v: u64| 100.0 * v as f64 / total.max(1) as f64;
    println!();
    println!("{:>10}  blocks in globals ({:.1} MiB, {:.1}%)", st.owned, mib(st.owned * bs as u64), pct(st.owned));
    println!("{:>10}  system blocks: label, allocation map, catalog", st.system);
    println!("{:>10}  free blocks ({:.1} MiB, {:.1}%)", st.free, mib(st.free * bs as u64), pct(st.free));
    println!("{total:>10}  total ({:.1} MiB, {} KB blocks)", mib(total * bs as u64), bs / 1024);

    println!();
    println!("reclaimable space");
    println!(
        "{:>10.1} MiB  free blocks at the end of the file (a truncate could return them)",
        mib(st.trailing_free * bs as u64)
    );
    println!(
        "{:>10.1} MiB  free blocks inside the file (reused by new data, not returned)",
        mib((st.free - st.trailing_free) * bs as u64)
    );
    println!(
        "{:>10.1} MiB  unused bytes inside blocks of globals ({:.1}% of their size)",
        mib(st.slack),
        100.0 * st.slack as f64 / (st.owned.max(1) * bs as u64) as f64
    );
    println!(
        "{:>10.1} MiB  estimate: blocks freed by compacting every global to {}% fill",
        mib(st.reclaimable_blocks() * bs as u64),
        stats::PACK_TARGET_PERCENT
    );

    println!();
    println!("block fill (blocks that are not big strings)");
    let max = st.fill_histogram.iter().copied().max().unwrap_or(0).max(1);
    for (i, &c) in st.fill_histogram.iter().enumerate() {
        let label = if i == 10 { "   100%".to_string() } else { format!("{:>3}-{:>2}%", i * 10, i * 10 + 9) };
        let bar = "#".repeat((c * 40 / max) as usize);
        println!("{label}  {c:>10}  {bar}");
    }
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
        print_stats(&db, &map, args.top);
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
