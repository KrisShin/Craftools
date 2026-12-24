//! 诊断：模拟 app 打开索引引擎，观察启动后 stats 变化与是否重复扫描。
use std::path::PathBuf;
use std::time::{Duration, Instant};
use craftools_index::{IndexOptions, SearchEngine};

fn main() {
    let data_dir = std::env::var_os("CRAFTOOLS_PROBE_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap()
                .join("Craftools")
                .join("index")
        });
    let secs: u64 = std::env::var("CRAFTOOLS_PROBE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let opts = IndexOptions {
        roots: vec![PathBuf::from("C:\\"), PathBuf::from("D:\\")],
        rules: craftools_index::default_exclusion_rules(),
        whitelist: vec![],
        data_dir,
    };
    let t0 = Instant::now();
    let engine = SearchEngine::open(opts).expect("open");
    println!("open took {:?}", t0.elapsed());
    let s = engine.stats();
    println!(
        "after open: entries={} scanning={} ready={} cache={}",
        s.entries, s.scanning, s.ready, s.cache_bytes
    );
    if std::env::var_os("CRAFTOOLS_PROBE_REBUILD").is_some() {
        engine.rebuild().expect("rebuild");
    } else {
        engine.start();
    }
    for i in 1..=secs {
        std::thread::sleep(Duration::from_secs(1));
        let s = engine.stats();
        println!(
            "t={:>2}s entries={} files={} dirs={} scanning={} ready={} scanned={} total={} excl={} cache={} err={}",
            i,
            s.entries,
            s.files,
            s.dirs,
            s.scanning,
            s.ready,
            s.progress_scanned,
            s.progress_total,
            s.excluded_entries,
            s.cache_bytes,
            engine.error_count()
        );
        if i == secs / 2 {
            let r = engine.search("chrome", 5);
            println!("search chrome -> {} results", r.len());
        }
    }
    engine.shutdown();
    let s = engine.stats();
    println!(
        "shutdown done; entries={} files={} dirs={} cache={} err={}",
        s.entries,
        s.files,
        s.dirs,
        s.cache_bytes,
        engine.error_count()
    );
}
