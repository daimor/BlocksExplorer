use anyhow::{bail, Result};
use blocksmap::db::Database;
use blocksmap::render::{write_bmp, write_png, Image, Options};
use blocksmap::json_string;
use blocksmap::progress::Reporter;
use blocksmap::stats;
use blocksmap::walk::{scan_with, BlockMap};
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
    /// Write the map as JSON for the web UI to this file (`-` for stdout) instead of drawing.
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
    /// With --json: draw at most this many cells; when the database has more blocks, each cell
    /// stands for a run of blocks (the global with most blocks in it, fill averaged).
    #[arg(long, value_name = "N")]
    max_cells: Option<u32>,
    /// Keep this JSON file updated with the scan progress; the scan stops when the file is deleted.
    #[arg(long, value_name = "FILE")]
    progress: Option<PathBuf>,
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

/// `{"blockSize":..,"blocks":..,"globals":[{"global":name,"blocks":[[block,fill],..]},..]}`: every
/// global of the catalog in order, also those without blocks, so the UI can assign colours by position.
///
/// With `max_cells` smaller than the block count the blocks are grouped: `group` blocks per cell, and
/// the numbers in `blocks` are cell numbers (1-based) instead of block numbers. A cell belongs to the
/// global that owns most of its blocks; its fill is the average over all of its blocks, free ones
/// counting as empty.
fn write_json(
    db: &Database,
    map: &BlockMap,
    path: &std::path::Path,
    max_cells: Option<u32>,
) -> Result<()> {
    use std::io::Write;
    let group = match max_cells {
        Some(m) if m > 0 && db.blocks > m => db.blocks.div_ceil(m),
        _ => 1,
    };
    let per_global = map.grouped(group);
    let mut out: Box<dyn Write> = if path.as_os_str() == "-" {
        Box::new(std::io::BufWriter::new(std::io::stdout().lock()))
    } else {
        Box::new(std::io::BufWriter::new(std::fs::File::create(path)?))
    };
    write!(
        out,
        "{{\"blockSize\":{},\"blocks\":{},\"group\":{group},\"cells\":{},\"globals\":[",
        db.block_size,
        db.blocks,
        db.blocks.div_ceil(group)
    )?;
    for (i, (name, blocks)) in map.globals.iter().zip(&per_global).enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        write!(out, "{{\"global\":{},\"blocks\":[", json_string(name))?;
        for (j, (n, fill)) in blocks.iter().enumerate() {
            if j > 0 {
                out.write_all(b",")?;
            }
            write!(out, "[{n},{fill}]")?;
        }
        out.write_all(b"]}")?;
    }
    out.write_all(b"]}\n")?;
    out.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut reporter = Reporter::new(args.progress.clone());
    match run(&args, &mut reporter) {
        Ok(()) => {
            reporter.finish();
            Ok(())
        }
        Err(e) => {
            reporter.fail(&format!("{e:#}"));
            Err(e)
        }
    }
}

fn run(args: &Args, reporter: &mut Reporter) -> Result<()> {
    let t = Instant::now();
    let db = Database::open_with(&args.database, &mut |d, n| reporter.update("index", d, n))?;
    let map = scan_with(&db, &mut |d, n| reporter.update("walk", d, n));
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

    if let Some(path) = &args.json {
        return write_json(&db, &map, path, args.max_cells);
    }

    // `--stats` alone is the fast path: scan, print, no image.
    if args.stats && args.output.is_none() && !args.bmp {
        return Ok(());
    }
    let output = args.output.clone().unwrap_or_else(|| PathBuf::from("."));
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
