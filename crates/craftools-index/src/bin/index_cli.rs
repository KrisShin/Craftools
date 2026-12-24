//! craftools-index CLI 冒烟工具：
//!   craftools-index-cli build --root <path> [--root <path> ...] --data <dir> [--no-default-exclusions]
//!   craftools-index-cli search <query> --data <dir> [--limit 20] [--bench [N]]
//!   craftools-index-cli stats --data <dir>

use std::path::PathBuf;
use std::time::{Duration, Instant};
use craftools_index::{default_exclusion_rules, IndexOptions, SearchEngine};

fn usage() -> ! {
    eprintln!(
        "usage:\n  \
         craftools-index-cli build --root <path> [--root <path> ...] --data <dir> [--no-default-exclusions]\n  \
         craftools-index-cli search <query> --data <dir> [--limit 20] [--bench [N]]\n  \
         craftools-index-cli stats --data <dir>"
    );
    std::process::exit(2);
}

fn fmt_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{} {}", n, UNITS[u])
    } else {
        format!("{:.1} {}", v, UNITS[u])
    }
}

fn cmd_build(args: &[String]) {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut data: Option<PathBuf> = None;
    let mut no_default_exclusions = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                roots.push(PathBuf::from(&args[i]));
            }
            "--data" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                data = Some(PathBuf::from(&args[i]));
            }
            "--no-default-exclusions" => no_default_exclusions = true,
            other => {
                eprintln!("unknown argument: {}", other);
                usage();
            }
        }
        i += 1;
    }
    let data = data.unwrap_or_else(|| usage());
    if roots.is_empty() {
        eprintln!("at least one --root is required");
        usage();
    }
    let rules = if no_default_exclusions {
        Vec::new()
    } else {
        default_exclusion_rules()
    };
    let opts = IndexOptions {
        roots,
        rules,
        whitelist: Vec::new(),
        data_dir: data.clone(),
    };
    let engine = match SearchEngine::open(opts) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("open failed: {:#}", e);
            std::process::exit(1);
        }
    };
    let t0 = Instant::now();
    engine.start();
    let mut last_print = Instant::now() - Duration::from_secs(10);
    loop {
        let st = engine.stats();
        if st.ready && !st.scanning {
            break;
        }
        if last_print.elapsed() >= Duration::from_millis(300) {
            last_print = Instant::now();
            eprintln!(
                "scanning... {}/{} entries  excluded={}  {:.1}s",
                st.progress_scanned,
                st.progress_total,
                st.excluded_entries,
                t0.elapsed().as_secs_f64()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let elapsed = t0.elapsed();
    let st = engine.stats();
    let manifest_path = data.join("manifest.json");
    let chunks = std::fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("chunks").and_then(|c| c.as_array().map(|a| a.len())))
        .unwrap_or(0);
    let on_disk: u64 = std::fs::read_dir(data.join("chunks"))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0);
    println!("build complete in {:.2}s", elapsed.as_secs_f64());
    println!(
        "entries={} files={} dirs={} excluded={} errors={} chunks={}",
        st.entries,
        st.files,
        st.dirs,
        st.excluded_entries,
        engine.error_count(),
        chunks
    );
    println!(
        "cache_bytes={} ({:.2} MiB, data section)  disk_bytes={} ({:.2} MiB, incl. manifest+names)",
        st.cache_bytes,
        st.cache_bytes as f64 / 1048576.0,
        on_disk,
        on_disk as f64 / 1048576.0
    );
    println!("manifest={}", manifest_path.display());
    engine.shutdown();
}

fn cmd_search(args: &[String]) {
    let mut query: Option<String> = None;
    let mut data: Option<PathBuf> = None;
    let mut limit: usize = 20;
    let mut bench: Option<u32> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                data = Some(PathBuf::from(&args[i]));
            }
            "--limit" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                limit = args[i].parse().unwrap_or(20);
            }
            "--bench" => {
                let mut n = 20u32;
                if i + 1 < args.len() {
                    if let Ok(v) = args[i + 1].parse::<u32>() {
                        n = v;
                        i += 1;
                    }
                }
                bench = Some(n.max(1));
            }
            other if query.is_none() && !other.starts_with("--") => {
                query = Some(other.to_string());
            }
            other => {
                eprintln!("unknown argument: {}", other);
                usage();
            }
        }
        i += 1;
    }
    let query = query.unwrap_or_else(|| usage());
    let data = data.unwrap_or_else(|| usage());
    let engine = match SearchEngine::open_existing(&data) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("open failed: {:#}", e);
            std::process::exit(1);
        }
    };
    let st = engine.stats();
    if !st.ready {
        eprintln!("warning: no complete snapshot found in data dir (entries={})", st.entries);
    }
    let t0 = Instant::now();
    let hits = engine.search(&query, limit);
    let first_ms = t0.elapsed().as_secs_f64() * 1000.0;
    for (idx, h) in hits.iter().enumerate() {
        println!(
            "{:>3}. {}  [{}]  {}  {}",
            idx + 1,
            h.name,
            if h.is_dir { "DIR" } else { "FILE" },
            fmt_size(h.size),
            h.path.display()
        );
    }
    println!(
        "query={:?} hits={} (limit {}) first={:.2} ms  snapshot_entries={}",
        query,
        hits.len(),
        limit,
        first_ms,
        st.entries
    );
    if let Some(n) = bench {
        let mut total = Duration::ZERO;
        let mut worst = Duration::ZERO;
        let mut count = 0usize;
        for _ in 0..n {
            let t = Instant::now();
            let r = engine.search(&query, limit);
            let d = t.elapsed();
            std::hint::black_box(&r);
            total += d;
            if d > worst {
                worst = d;
            }
            count += 1;
        }
        let avg = total.as_secs_f64() * 1000.0 / count.max(1) as f64;
        println!(
            "bench: {} runs  avg={:.2} ms  first={:.2} ms  worst={:.2} ms",
            n,
            avg,
            first_ms,
            worst.as_secs_f64() * 1000.0
        );
    }
    engine.shutdown();
}

fn cmd_stats(args: &[String]) {
    let mut data: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--data" {
            i += 1;
            if i >= args.len() {
                usage();
            }
            data = Some(PathBuf::from(&args[i]));
        } else {
            eprintln!("unknown argument: {}", args[i]);
            usage();
        }
        i += 1;
    }
    let data = data.unwrap_or_else(|| usage());
    let t0 = Instant::now();
    let engine = match SearchEngine::open_existing(&data) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("open failed: {:#}", e);
            std::process::exit(1);
        }
    };
    let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let st = engine.stats();
    println!("data_dir: {}", data.display());
    println!("open_ms: {:.2}", open_ms);
    println!("ready: {}", st.ready);
    println!("scanning: {}", st.scanning);
    println!("entries: {}", st.entries);
    println!("files: {}", st.files);
    println!("dirs: {}", st.dirs);
    println!(
        "cache_bytes: {} ({:.2} MiB)",
        st.cache_bytes,
        st.cache_bytes as f64 / 1048576.0
    );
    println!("excluded_entries: {}", st.excluded_entries);
    println!("last_updated: {}", st.last_updated);
    engine.shutdown();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    match args[0].as_str() {
        "build" => cmd_build(&args[1..]),
        "search" => cmd_search(&args[1..]),
        "stats" => cmd_stats(&args[1..]),
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("unknown command: {}", other);
            usage();
        }
    }
}
