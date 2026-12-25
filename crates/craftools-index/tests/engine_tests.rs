//! craftools-index 集成测试：临时目录构造目录树，验证构建→mmap 加载→查询一致、排除/白名单、
//! 查询语法、watcher 实时增量、启动对账、manifest 损坏回退与重建。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use craftools_index::{
    default_exclusion_rules, ExclusionRule, IndexOptions, IndexStats, RuleKind, SearchEngine,
    SearchResult,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("craftoolsidx_{}_{}_{}_{}", tag, pid, ts, n));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        clear_attrs_recursive(&self.path);
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn clear_attrs_recursive(p: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_NORMAL};
    fn set_normal(p: &Path) {
        let w: Vec<u16> = p.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_NORMAL);
        }
    }
    if let Ok(md) = fs::symlink_metadata(p) {
        if md.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    clear_attrs_recursive(&e.path());
                }
            }
        }
    }
    set_normal(p);
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, bytes).expect("write file");
}

fn set_hidden(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES,
    };
    let w: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let attrs = GetFileAttributesW(PCWSTR(w.as_ptr()));
        let _ = SetFileAttributesW(
            PCWSTR(w.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(attrs | FILE_ATTRIBUTE_HIDDEN.0),
        );
    }
}

fn opts_for(root: &Path, data: &Path, whitelist: Vec<PathBuf>) -> IndexOptions {
    IndexOptions {
        roots: vec![root.to_path_buf()],
        rules: default_exclusion_rules(),
        whitelist,
        data_dir: data.to_path_buf(),
    }
}

fn names(res: &[SearchResult]) -> Vec<String> {
    res.iter().map(|r| r.name.clone()).collect()
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut cond: F) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Unix 秒 → UTC (year, month, day)（用于 dm: 过滤测试）。
fn civil_from_unix(secs: i64) -> (i64, i64, i64) {
    let z = secs.div_euclid(86400) + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

const BIG_SIZE: u64 = 5 * 1024 * 1024 * 1024 + 123;
const LONG_NAME: &str = "this_is_a_very_long_file_name_used_to_test_the_name_pool_and_meta_length_field_0123456789_abcdefghijklmnopqrstuvwxyz_ABCDEFGHIJKLMNOPQRSTUVWXYZ_end.txt";

fn build_sample_tree(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // 中文/英文/长名
    write_file(&root.join("报告.docx"), &vec![b'x'; 300]);
    write_file(&root.join("中文目录").join("子文件.txt"), b"hello");
    write_file(&root.join("中文目录").join("深层").join("文档.md"), b"# doc");
    write_file(&root.join("中文说明.txt"), b"note");
    write_file(&root.join(LONG_NAME), b"long name body");
    write_file(&root.join("my report final.txt"), b"phrase content");
    // 排序质量
    write_file(&root.join("foo"), b"exact");
    write_file(&root.join("foo.txt"), b"prefix-dot");
    write_file(&root.join("foobar.txt"), b"prefix-bar");
    write_file(&root.join("xfoo.txt"), b"substring");
    // 隐藏（Windows 属性 + 点开头）
    write_file(&root.join("hidden_win.txt"), b"secret");
    set_hidden(&root.join("hidden_win.txt"));
    write_file(&root.join(".dotfile"), b"dot");
    // 嵌套
    write_file(&root.join("nested").join("a").join("b").join("c.txt"), &vec![b'z'; 5000]);
    // 大小过滤样本
    write_file(&root.join("zz_tiny.bin"), &[7u8; 10]);
    write_file(&root.join("zz_mid.bin"), &vec![7u8; 2048]);
    write_file(&root.join("zz_large.bin"), &vec![7u8; 200_000]);
    // 大文件（稀疏：只设置长度，不写数据）
    {
        let f = fs::File::create(root.join("big.bin"))?;
        f.set_len(BIG_SIZE)?;
    }
    // 排除目录（任意层级）
    write_file(
        &root.join("nested").join("node_modules").join("pkg").join("index.js"),
        b"js",
    );
    write_file(&root.join("sub").join("target").join("skip.txt"), b"skip");
    write_file(&root.join("sub").join("keep.txt"), b"keep");
    write_file(&root.join(".git").join("config"), b"[core]");
    // 顶层 node_modules 整目录跳过
    write_file(&root.join("node_modules").join("top_index.js"), b"top");
    // 白名单：root/target 下的内容应被索引
    write_file(&root.join("target").join("keep.txt"), b"whitelisted");
    Ok(())
}

#[test]
fn default_rules_cover_prd_list() {
    let rules = default_exclusion_rules();
    let dirs: Vec<&str> = rules
        .iter()
        .filter(|r| r.kind == RuleKind::DirName)
        .map(|r| r.pattern.as_str())
        .collect();
    for expected in [
        ".git", ".svn", ".hg", "node_modules", "bower_components", "jspm_packages", ".cache",
        "Cache", "Caches", "Code Cache", "GPUCache", "ShaderCache", "DawnCache", "Crashpad",
        "INetCache", "WebCache", "node-compile-cache", ".npm", ".yarn", "yarn-cache",
        ".pnpm-store", ".gradle", ".m2", ".nuget", ".cargo", ".rustup", "__pycache__", ".venv",
        "venv", ".tox", ".mypy_cache", ".pytest_cache", ".ruff_cache", "target", "Temp", "tmp",
        "WinSxS",
    ] {
        assert!(dirs.contains(&expected), "missing dir rule {}", expected);
    }
    assert_eq!(dirs.len(), 37);
    let paths: Vec<&str> = rules
        .iter()
        .filter(|r| r.kind == RuleKind::PathPrefix)
        .map(|r| r.pattern.as_str())
        .collect();
    assert_eq!(paths, vec![r"C:\ProgramData\Microsoft\Windows\Containers"]);
    let ids: Vec<&str> = rules.iter().map(|r| r.id.as_str()).collect();
    assert!(ids.contains(&"dir:.git"));
    assert!(ids.contains(&r"path:C:\ProgramData\Microsoft\Windows\Containers"));
    assert!(rules.iter().all(|r| r.enabled && r.builtin));
    for name in ["build", "dist", "out", "obj", "bin", "vendor"] {
        assert!(
            !dirs.contains(&name),
            "{} must not be excluded by default",
            name
        );
    }
}

#[test]
fn build_query_reload_mmap_consistency() {
    let tmp = TempDir::new("main");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    fs::create_dir_all(&root).unwrap();
    build_sample_tree(&root).unwrap();
    let whitelist = vec![root.join("target")];

    let engine = SearchEngine::open(opts_for(&root, &data, whitelist.clone())).unwrap();
    assert!(!engine.stats().ready);
    engine.start();
    assert!(
        engine.wait_until_ready(Duration::from_secs(30)),
        "build did not finish: {:?}",
        engine.stats()
    );
    let st = engine.stats();
    assert!(st.ready && !st.scanning);
    assert!(st.entries > 20, "entries {}", st.entries);
    assert_eq!(st.entries, st.files + st.dirs);
    assert!(st.excluded_entries >= 4, "excluded {}", st.excluded_entries);
    assert!(st.cache_bytes > 0);

    let year = civil_from_unix(now_unix()).0;
    let queries: &[&str] = &[
        "报告",
        "子文件.txt",
        "中文目录\\子文件",
        "中文目录/子文件",
        "深层",
        "文档.md",
        LONG_NAME,
        "this_is_a_very_long_file",
        "report final",
        "\"my report final\"",
        "foo",
        "ext:txt foo",
        "ext:txt,docx 报告",
        "ext:md 文档",
        "报告|深层",
        "报告 | 深层",
        "foo !foobar",
        "zz_ !mid",
        "size:<1kb zz_",
        "size:>1kb size:<100kb zz_",
        "size:1kb..100kb zz_",
        "size:>100kb zz_",
        "size:>4gb",
        "size:>4gb big",
        &format!("dm:{}", year),
        "dm:>2000-01-01 报告",
        "dm:<2000-01-01",
        &format!("dm:{}-01", year),
        "folder:中文",
        "file:中文",
        "folder:",
        "file:",
        "*中文目录\\*.txt",
        "*.rs",
        "c.txt",
        "dotfile",
        "hidden_win",
        "keep.txt",
        "skip.txt",
        "index.js",
        "node_modules",
        "sub\\keep",
        "nested/a/b",
        r"nested\a\b\c",
        "",
        "   ",
    ];
    let mut baseline: HashMap<String, Vec<(String, bool, u64, u32)>> = HashMap::new();
    for q in queries {
        let res = engine.search(q, 50);
        baseline.insert(
            q.to_string(),
            res.iter()
                .map(|r| (r.path.to_string_lossy().into_owned(), r.is_dir, r.size, r.modified))
                .collect(),
        );
    }
    let get = |q: &str| -> Vec<SearchResult> { engine.search(q, 50) };

    // 中文名
    let r = get("报告");
    assert_eq!(names(&r), vec!["报告.docx"]);
    assert!(!r[0].is_dir);
    assert_eq!(r[0].size, 300);
    assert!(r[0].modified > 0);
    assert_eq!(r[0].path, root.join("报告.docx"));

    // 路径片段（\ 与 / 等价）
    for q in ["中文目录\\子文件", "中文目录/子文件"] {
        let r = get(q);
        assert_eq!(names(&r), vec!["子文件.txt"], "query {}", q);
    }
    // 长名
    let r = get(LONG_NAME);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].name, LONG_NAME);

    // 隐藏文件可搜
    assert_eq!(names(&get("hidden_win")), vec!["hidden_win.txt"]);
    assert_eq!(names(&get("dotfile")), vec![".dotfile"]);

    // 引号短语 / AND
    assert_eq!(
        names(&get("\"my report final\"")),
        vec!["my report final.txt"]
    );
    assert_eq!(names(&get("my report final")), vec!["my report final.txt"]);
    assert!(get("\"final report\"").is_empty());

    // 排序：名称完全相等 > 前缀 > 子串，其次不区分大小写名称升序
    let r = get("foo");
    assert_eq!(names(&r), vec!["foo", "foo.txt", "foobar.txt", "xfoo.txt"]);
    let r = get("FOO");
    assert_eq!(names(&r), vec!["foo", "foo.txt", "foobar.txt", "xfoo.txt"]);

    // 取反 / OR
    let r = get("foo !foobar");
    assert_eq!(names(&r), vec!["foo", "foo.txt", "xfoo.txt"]);
    let mut or_names = names(&get("报告|深层"));
    or_names.sort();
    assert_eq!(or_names, vec!["报告.docx", "深层"]);
    let mut or_names2 = names(&get("报告 | 深层"));
    or_names2.sort();
    assert_eq!(or_names2, vec!["报告.docx", "深层"]);

    // 扩展名
    let r = get("ext:docx 报告");
    assert_eq!(names(&r), vec!["报告.docx"]);
    let mut txt_foo = names(&get("ext:txt foo"));
    txt_foo.sort();
    assert_eq!(txt_foo, vec!["foo.txt", "foobar.txt", "xfoo.txt"]);
    assert_eq!(names(&get("ext:md 文档")), vec!["文档.md"]);
    assert!(get("ext:pdf").is_empty());

    // 大小过滤
    assert_eq!(names(&get("size:<1kb zz_")), vec!["zz_tiny.bin"]);
    assert_eq!(names(&get("size:>1kb size:<100kb zz_")), vec!["zz_mid.bin"]);
    assert_eq!(names(&get("size:1kb..100kb zz_")), vec!["zz_mid.bin"]);
    assert_eq!(names(&get("size:>100kb zz_")), vec!["zz_large.bin"]);
    assert_eq!(names(&get("zz_ !mid size:>100b")), vec!["zz_large.bin"]);
    assert_eq!(
        names(&get("zz_ !mid !large size:>100b")),
        Vec::<String>::new()
    );
    assert_eq!(names(&get("zz_ !mid")), vec!["zz_large.bin", "zz_tiny.bin"]);
    // 4GiB 溢出表
    let r = get("big.bin");
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].size, BIG_SIZE);
    let r = get("size:>4gb");
    assert_eq!(names(&r), vec!["big.bin"]);
    assert_eq!(r[0].size, BIG_SIZE);

    // 日期过滤
    let r = get(&format!("dm:{} 报告", year));
    assert_eq!(names(&r), vec!["报告.docx"]);
    let r = get("dm:>2000-01-01 报告");
    assert_eq!(names(&r), vec!["报告.docx"]);
    assert!(get("dm:<2000-01-01").is_empty());
    assert_eq!(
        names(&get(&format!("dm:{}-01-01..{} 报告", year, year))),
        vec!["报告.docx"]
    );

    // folder: / file:
    assert_eq!(names(&get("folder:中文")), vec!["中文目录"]);
    assert!(get("folder:中文")[0].is_dir);
    assert_eq!(names(&get("file:中文")), vec!["中文说明.txt"]);
    assert!(get("folder:").iter().all(|r| r.is_dir));
    assert!(!get("folder:").is_empty());
    assert!(get("file:").iter().all(|r| !r.is_dir));

    // 通配符
    let r = get("*中文目录\\*.txt");
    assert_eq!(names(&r), vec!["子文件.txt"]);
    assert!(get("*.rs").is_empty());
    let r = get("*.md");
    assert_eq!(names(&r), vec!["文档.md"]);

    // 排除与白名单
    assert!(get("index.js").is_empty(), "excluded dir content indexed");
    assert_eq!(names(&get("node_modules")), vec!["node_modules"]);
    assert!(get("node_modules")[0].is_dir);
    assert!(get("skip.txt").is_empty(), "excluded path content indexed");
    let keeps = get("keep.txt");
    assert_eq!(names(&keeps), vec!["keep.txt", "keep.txt"]);
    assert!(keeps.iter().any(|k| k.path == root.join("target").join("keep.txt")));
    assert!(keeps.iter().any(|k| k.path == root.join("sub").join("keep.txt")));
    assert!(get("config").is_empty());
    assert!(get("top_index.js").is_empty());

    // 空查询
    assert!(get("").is_empty());
    assert!(get("   ").is_empty());

    // limit 生效
    let small = engine.search("zz_", 2);
    assert_eq!(small.len(), 2);
    let all_s = engine.search("zz_", 50);
    assert_eq!(all_s.len(), 3);

    let entries_before = st.entries;
    let files_before = st.files;
    let dirs_before = st.dirs;
    let cache_before = st.cache_bytes;
    engine.shutdown();
    drop(engine);

    // manifest 与 chunk 二进制布局校验
    let manifest_text = fs::read_to_string(data.join("manifest.json")).expect("manifest.json");
    let manifest: serde_json::Value = serde_json::from_str(&manifest_text).expect("manifest json");
    assert_eq!(manifest["format"], 1);
    assert_eq!(manifest["config_hash"].as_str().unwrap().len(), 64);
    let chunks = manifest["chunks"].as_array().expect("chunks array");
    assert!(!chunks.is_empty());
    let mut total_entries = 0u64;
    for c in chunks {
        assert_eq!(c["complete"], true);
        let rel = c["file"].as_str().unwrap().replace('/', "\\");
        let raw = fs::read(data.join(&rel)).expect("chunk file");
        assert_eq!(&raw[0..8], b"CRFTCHK1");
        let version = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        assert_eq!(version, 1);
        let n = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
        assert_eq!(n as u64, c["entry_count"].as_u64().unwrap());
        let meta_off = u64::from_le_bytes(raw[16..24].try_into().unwrap()) as usize;
        let name_off_off = u64::from_le_bytes(raw[24..32].try_into().unwrap()) as usize;
        let names_off = u64::from_le_bytes(raw[32..40].try_into().unwrap()) as usize;
        let names_len = u64::from_le_bytes(raw[40..48].try_into().unwrap()) as usize;
        let parent_off = u64::from_le_bytes(raw[48..56].try_into().unwrap()) as usize;
        let file_size = u64::from_le_bytes(raw[56..64].try_into().unwrap()) as usize;
        assert_eq!(meta_off, 64);
        let align8 = |x: usize| (x + 7) & !7;
        assert_eq!(name_off_off, align8(meta_off + 4 * n));
        assert_eq!(names_off, align8(name_off_off + 4 * n));
        assert_eq!(parent_off, align8(names_off + names_len));
        assert!(names_off + names_len <= raw.len());
        assert!(raw.len() >= file_size);
        assert_eq!(names_len, c["name_bytes"].as_u64().unwrap() as usize);
        // 20 B/条 + 名字字节 + header + 对齐填充
        assert!(raw.len() as u64 >= 64 + 20 * n as u64 + names_len as u64);
        for i in 0..n {
            let meta = u32::from_le_bytes(
                raw[meta_off + 4 * i..meta_off + 4 * i + 4].try_into().unwrap(),
            );
            let len = (meta & 0xff) as usize;
            let noff = u32::from_le_bytes(
                raw[name_off_off + 4 * i..name_off_off + 4 * i + 4].try_into().unwrap(),
            ) as usize;
            assert!(len > 0 && len <= 255);
            assert!(noff + len <= names_len);
            let parent = u32::from_le_bytes(
                raw[parent_off + 4 * i..parent_off + 4 * i + 4].try_into().unwrap(),
            );
            if parent != u32::MAX {
                assert!((parent as usize) < n);
            }
        }
        total_entries += n as u64;
    }
    assert_eq!(total_entries, entries_before);

    // 从 mmap 重新加载（不启动后台线程）即可搜索，结果与首次完全一致
    let engine2 = SearchEngine::open(opts_for(&root, &data, whitelist.clone())).unwrap();
    let st2 = engine2.stats();
    assert!(st2.ready, "snapshot should be ready after open");
    assert!(!st2.scanning);
    assert_eq!(st2.entries, entries_before);
    assert_eq!(st2.files, files_before);
    assert_eq!(st2.dirs, dirs_before);
    assert_eq!(st2.cache_bytes, cache_before);
    for q in queries {
        let res = engine2.search(q, 50);
        let got: Vec<(String, bool, u64, u32)> = res
            .iter()
            .map(|r| (r.path.to_string_lossy().into_owned(), r.is_dir, r.size, r.modified))
            .collect();
        assert_eq!(
            &got,
            baseline.get(*q).unwrap(),
            "query {:?} differs after reload",
            q
        );
    }
    assert_eq!(engine2.stats().entries, entries_before);
}

#[test]
fn path_prefix_rule_applies() {
    let tmp = TempDir::new("rules");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("prefix_excl").join("deep").join("pf_secret.txt"), b"x");
    write_file(&root.join("other").join("pf_secret2.txt"), b"x");
    let mut rules = default_exclusion_rules();
    rules.push(ExclusionRule {
        id: format!("path:{}", root.join("prefix_excl").display()),
        pattern: root.join("prefix_excl").display().to_string(),
        kind: RuleKind::PathPrefix,
        enabled: true,
        builtin: false,
    });
    let opts = IndexOptions {
        roots: vec![root.clone()],
        rules,
        whitelist: vec![],
        data_dir: data.clone(),
    };
    let engine = SearchEngine::open(opts).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert!(engine.search("pf_secret.txt", 10).is_empty());
    assert_eq!(names(&engine.search("pf_secret2", 10)), vec!["pf_secret2.txt"]);
    engine.shutdown();
}

#[test]
fn corrupt_manifest_and_missing_chunk_fallback() {
    let tmp = TempDir::new("corrupt");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("docs").join("alpha_unique.txt"), b"alpha");
    write_file(&root.join("docs").join("beta_unique.txt"), b"beta");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("alpha_unique", 10).len(), 1);
    let entries = engine.stats().entries;
    engine.shutdown();
    drop(engine);

    // 1) manifest 损坏 → open 不 panic，回退为重建
    fs::write(data.join("manifest.json"), b"{ this is not valid json").unwrap();
    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(!engine.stats().ready);
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("alpha_unique", 10).len(), 1);
    assert_eq!(engine.stats().entries, entries);
    engine.shutdown();
    drop(engine);

    // 2) manifest 版本不符 → 回退为重建
    let mut v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(data.join("manifest.json")).unwrap()).unwrap();
    v["format"] = serde_json::json!(999);
    fs::write(data.join("manifest.json"), serde_json::to_vec(&v).unwrap()).unwrap();
    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(!engine.stats().ready);
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("beta_unique", 10).len(), 1);
    engine.shutdown();
    drop(engine);

    // 3) chunk CRC 损坏 → 该 chunk 被丢弃并在 start 后重建
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(data.join("manifest.json")).unwrap()).unwrap();
    let target = v["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["entry_count"].as_u64().unwrap() > 0)
        .expect("non-empty chunk");
    let chunk_file = target["file"].as_str().unwrap().replace('/', "\\");
    let mut bytes = fs::read(data.join(&chunk_file)).unwrap();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    fs::write(data.join(&chunk_file), &bytes).unwrap();
    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    // 损坏的 chunk 被丢弃（其余 chunk 仍可用），start() 后重建
    assert!(engine.search("alpha_unique", 10).is_empty());
    assert!(engine.search("beta_unique", 10).is_empty());
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("alpha_unique", 10).len(), 1);
    assert_eq!(engine.search("beta_unique", 10).len(), 1);
    assert_eq!(engine.stats().entries, entries);
    engine.shutdown();
    drop(engine);

    // 4) chunk 文件缺失 → 回退重建
    let v: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(data.join("manifest.json")).unwrap()).unwrap();
    for c in v["chunks"].as_array().unwrap() {
        let f = c["file"].as_str().unwrap().replace('/', "\\");
        let _ = fs::remove_file(data.join(f));
    }
    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(!engine.stats().ready);
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("alpha_unique", 10).len(), 1);
    assert_eq!(engine.search("beta_unique", 10).len(), 1);
    engine.shutdown();
}

fn wait_search(engine: &SearchEngine, q: &str, pred: impl Fn(&[SearchResult]) -> bool) -> bool {
    wait_until(Duration::from_secs(4), || pred(&engine.search(q, 20)))
}

#[test]
fn watcher_live_add_rename_delete_and_flush() {
    let tmp = TempDir::new("watch");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    let watched = root.join("watched");
    write_file(&watched.join("initial.txt"), b"initial");
    write_file(&root.join("top_keep.txt"), b"top");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("initial", 10).len(), 1);
    // 给 watcher 线程一点启动时间
    std::thread::sleep(Duration::from_millis(200));

    // 1) 新建
    write_file(&watched.join("new_file.txt"), b"new content");
    assert!(
        wait_search(&engine, "new_file", |r| r
            .len()
            == 1
            && r[0].path == watched.join("new_file.txt")),
        "new file not visible via watcher"
    );

    // 2) 改名
    fs::rename(watched.join("new_file.txt"), watched.join("renamed_file.txt")).unwrap();
    assert!(
        wait_search(&engine, "renamed_file", |r| r
            .len()
            == 1
            && r[0].path == watched.join("renamed_file.txt")),
        "renamed file not visible"
    );
    assert!(
        wait_search(&engine, "new_file", |r| r.is_empty()),
        "old name still visible after rename"
    );

    // 3) 内容修改（大小变化 → size 过滤可见）
    write_file(&watched.join("renamed_file.txt"), &vec![b'q'; 5000]);
    assert!(
        wait_search(&engine, "renamed_file size:>1kb", |r| r.len() == 1
            && r[0].size == 5000),
        "file size update not visible"
    );

    // 4) 删除
    fs::remove_file(watched.join("renamed_file.txt")).unwrap();
    assert!(
        wait_search(&engine, "renamed_file", |r| r.is_empty()),
        "deleted file still visible"
    );

    // 5) 新建子目录及其中的文件
    write_file(&watched.join("subdir").join("inside_subdir.txt"), b"inside");
    assert!(
        wait_search(&engine, "inside_subdir", |r| r.len() == 1
            && r[0].path == watched.join("subdir").join("inside_subdir.txt")),
        "file in newly created dir not visible"
    );

    // 6) 根下直接新建文件（root chunk）
    write_file(&root.join("root_new.txt"), b"root new");
    assert!(
        wait_search(&engine, "root_new", |r| r.len() == 1
            && r[0].path == root.join("root_new.txt")),
        "root-level file not visible"
    );

    // 7) 根下新建一级目录（新的 top chunk）
    write_file(&root.join("newtop").join("top_inner.txt"), b"inner");
    assert!(
        wait_search(&engine, "top_inner", |r| r.len() == 1
            && r[0].path == root.join("newtop").join("top_inner.txt")),
        "file in new top-level dir not visible"
    );

    // 8) 删除整个目录（含子文件）
    fs::remove_dir_all(watched.join("subdir")).unwrap();
    assert!(
        wait_search(&engine, "inside_subdir", |r| r.is_empty()),
        "file under deleted dir still visible"
    );
    assert!(
        wait_search(&engine, "subdir", |r| r.is_empty()),
        "deleted dir entry still visible"
    );

    // 优雅关闭：delta 改动应被重写回 chunk/manifest
    engine.shutdown();
    drop(engine);

    let engine2 = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(engine2.stats().ready);
    assert_eq!(
        engine2.search("root_new", 10).len(),
        1,
        "root_new not persisted"
    );
    assert_eq!(
        engine2.search("top_inner", 10).len(),
        1,
        "top_inner not persisted"
    );
    assert_eq!(engine2.search("inside_subdir", 10).len(), 0);
    assert_eq!(engine2.search("renamed_file", 10).len(), 0);
    assert_eq!(engine2.search("initial", 10).len(), 1);
    assert_eq!(engine2.search("top_keep", 10).len(), 1);
}

#[test]
fn startup_reconcile_catches_offline_changes() {
    let tmp = TempDir::new("reconcile");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("r").join("sub").join("file1.txt"), b"one");
    write_file(&root.join("r").join("sub").join("file2.txt"), b"two");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("file1", 10).len(), 1);
    engine.shutdown();
    drop(engine);

    // 目录 mtime 在索引格式中按 Unix 秒存储：等到下一秒再制造离线变更，保证 mtime 变化可见
    let t0 = now_unix();
    while now_unix() <= t0 {
        std::thread::sleep(Duration::from_millis(20));
    }

    // 离线变更（软件关闭期间）
    write_file(&root.join("r").join("sub").join("offline_new.txt"), b"offline");
    fs::remove_file(root.join("r").join("sub").join("file1.txt")).unwrap();
    write_file(&root.join("r").join("newdir").join("x_offline.txt"), b"x");
    write_file(&root.join("root_offline.txt"), b"root offline");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    let st = engine.stats();
    assert!(
        st.ready && !st.scanning,
        "snapshot should be searchable immediately"
    );
    assert_eq!(engine.search("file2", 10).len(), 1);
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(10)));
    assert!(
        wait_search(&engine, "offline_new", |r| r.len() == 1),
        "reconcile missed new file: stats={:?} errors={}",
        engine.stats(),
        engine.error_count()
    );
    assert!(
        // 模糊匹配开启后缺失的 file1 可能以单字符容错命中 file2，只断言被删条目已消失。
        wait_search(&engine, "file1", |r| r.iter().all(|x| x.name != "file1.txt")),
        "reconcile missed deleted file"
    );
    assert!(
        wait_search(&engine, "x_offline", |r| r.len() == 1),
        "reconcile missed new subdir file"
    );
    assert!(
        wait_search(&engine, "root_offline", |r| r.len() == 1),
        "reconcile missed new root-level file"
    );
    assert_eq!(engine.search("file2", 10).len(), 1);
    engine.shutdown();
}

#[test]
fn shutdown_fast_discards_pending_delta_and_next_start_reconcile_recovers_it() {
    let tmp = TempDir::new("fastshutdown");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("watched").join("seed.txt"), b"seed");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    engine.shutdown_fast();
    drop(engine);

    // 目录 mtime 在索引格式中按 Unix 秒存储：等到下一秒再产生运行期变更，
    // 保证下次启动对账能观察到目录 mtime 与 chunk 内记录值不同。
    let t0 = now_unix();
    while now_unix() <= t0 {
        std::thread::sleep(Duration::from_millis(20));
    }

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    std::thread::sleep(Duration::from_millis(200));
    write_file(&root.join("watched").join("only_in_delta.txt"), b"delta");
    assert!(wait_search(&engine, "only_in_delta", |r| r.len() == 1));

    engine.shutdown_fast();
    drop(engine);

    let disk = SearchEngine::open_existing(&data).unwrap();
    assert!(
        disk.search("only_in_delta", 10).is_empty(),
        "shutdown_fast must not rewrite chunks from pending delta"
    );
    drop(disk);

    let recovered = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    recovered.start();
    assert!(recovered.wait_until_ready(Duration::from_secs(20)));
    assert!(
        wait_search(&recovered, "only_in_delta", |r| r.len() == 1),
        "startup reconcile missed change discarded by shutdown_fast"
    );
    recovered.shutdown_fast();
}

#[test]
fn concurrent_search_during_build_is_safe() {
    let tmp = TempDir::new("concurrent");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    for d in 0..6 {
        for f in 0..60 {
            write_file(
                &root
                    .join(format!("dir{}", d))
                    .join(format!("sub{}", f % 7))
                    .join(format!("item_{}_{}.txt", d, f)),
                b"payload",
            );
        }
    }
    let engine = std::sync::Arc::new(SearchEngine::open(opts_for(&root, &data, vec![])).unwrap());
    engine.start();
    // 构建期间并发搜索（任意时刻可调用、线程安全）
    let mut workers = Vec::new();
    for _ in 0..4 {
        let e = engine.clone();
        workers.push(std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut seen = 0usize;
            while Instant::now() < deadline {
                let r = e.search("item_3_", 100);
                assert!(r.len() <= 100);
                assert!(r.iter().all(|x| x.name.contains("item_3_")));
                seen = seen.max(r.len());
                let st = e.stats();
                if st.ready && !st.scanning {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            seen
        }));
    }
    for w in workers {
        let seen = w.join().unwrap();
        if engine.wait_until_ready(Duration::from_secs(20)) {
            let _ = seen;
        }
    }
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("item_3_", 100).len(), 60);
    assert_eq!(engine.search("item_", 500).len(), 360);
    let st = engine.stats();
    assert_eq!(st.files, 360);
    engine.shutdown();
}

#[test]
fn rebuild_clears_cache_and_rescans() {
    let tmp = TempDir::new("rebuild");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("d").join("first_file.txt"), b"first");
    write_file(&root.join("d").join("second_file.txt"), b"second");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("first_file", 10).len(), 1);
    engine.shutdown();

    // 关闭后改变磁盘内容，再 rebuild
    fs::remove_file(root.join("d").join("first_file.txt")).unwrap();
    write_file(&root.join("d").join("third_file.txt"), b"third");
    engine.rebuild().unwrap();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("first_file", 10).len(), 0);
    assert_eq!(engine.search("third_file", 10).len(), 1);
    assert_eq!(engine.search("second_file", 10).len(), 1);
    let st = engine.stats();
    assert!(st.ready && !st.scanning);
    engine.shutdown();

    // 重建后的快照可被重新加载
    let engine2 = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    let st2: IndexStats = engine2.stats();
    assert!(st2.ready);
    assert_eq!(st2.entries, st.entries);
    assert_eq!(engine2.search("third_file", 10).len(), 1);
    assert_eq!(engine2.search("first_file", 10).len(), 0);
}

#[test]
fn multi_root_build() {
    let tmp = TempDir::new("multiroot");
    let r1 = tmp.path().join("root1");
    let r2 = tmp.path().join("root2");
    let data = tmp.path().join("data");
    write_file(&r1.join("one").join("alpha_multi.txt"), b"a");
    write_file(&r2.join("two").join("beta_multi.txt"), b"b");
    let opts = IndexOptions {
        roots: vec![r1.clone(), r2.clone()],
        rules: default_exclusion_rules(),
        whitelist: vec![],
        data_dir: data.clone(),
    };
    let engine = SearchEngine::open(opts).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("alpha_multi", 10).len(), 1);
    assert_eq!(engine.search("beta_multi", 10).len(), 1);
    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(data.join("manifest.json")).unwrap()).unwrap();
    let chunks = manifest["chunks"].as_array().unwrap();
    // 2 roots × (root chunk + 1 subdir chunk) = 4
    assert_eq!(chunks.len(), 4);
    engine.shutdown();
}

#[test]
fn excluded_dir_changes_ignored_without_delta_explosion() {
    let tmp = TempDir::new("exclwatch");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("app").join("keep.txt"), b"keep");
    write_file(&root.join("app").join("docs").join("doc.txt"), b"doc");
    write_file(&root.join("app").join("Cache").join("old.txt"), b"old");
    write_file(
        &root.join("app").join("Code Cache").join("js").join("a.js"),
        b"js",
    );

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("keep.txt", 10).len(), 1);
    assert!(engine.search("old.txt", 10).is_empty());
    assert!(engine.search("a.js", 10).is_empty());
    // 排除目录自身作为目录条目保留（不展开子项）
    let excluded_dirs = names(&engine.search("folder:", 50));
    assert!(excluded_dirs.contains(&"Cache".to_string()));
    assert!(excluded_dirs.contains(&"Code Cache".to_string()));
    engine.shutdown();
    drop(engine);

    // 重新打开（加载快照 → 启动对账 + watcher），在排除目录内制造大量变更
    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(engine.stats().ready);
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    std::thread::sleep(Duration::from_millis(300));
    let baseline = engine.stats().entries;

    // 等待进入下一秒，确保目录 mtime 变化至少 1s（若被误判会触发对账/重枚举）
    let t0 = now_unix();
    while now_unix() <= t0 {
        std::thread::sleep(Duration::from_millis(20));
    }

    for i in 0..40 {
        write_file(
            &root
                .join("app")
                .join("Cache")
                .join(format!("sub{}", i % 4))
                .join(format!("cache_{}.bin", i)),
            b"cache",
        );
        write_file(
            &root
                .join("app")
                .join("Code Cache")
                .join("js")
                .join(format!("chunk_{}.js", i)),
            b"js",
        );
    }
    fs::remove_file(root.join("app").join("Cache").join("old.txt")).unwrap();
    // 正常目录中的真实变更仍需被 watcher 捕获
    write_file(&root.join("app").join("docs").join("real_new.txt"), b"real");
    assert!(
        wait_search(&engine, "real_new", |r| r.len() == 1),
        "watcher missed real change"
    );
    // 等待防抖窗口过后，排除目录内容不应出现在索引中，也不应膨胀 delta
    std::thread::sleep(Duration::from_millis(600));
    assert!(engine.search("cache_", 50).is_empty());
    assert!(engine.search("chunk_", 50).is_empty());
    assert!(engine.search("old.txt", 10).is_empty());
    assert_eq!(
        engine.stats().entries,
        baseline + 1,
        "excluded-dir events leaked into delta: {:?}",
        engine.stats()
    );
    engine.shutdown();

    // 关闭后重开：持久化结果一致
    let engine2 = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(engine2.stats().ready);
    assert_eq!(engine2.stats().entries, baseline + 1);
    assert_eq!(engine2.search("real_new", 10).len(), 1);
    assert!(engine2.search("cache_", 50).is_empty());
    assert!(engine2.search("old.txt", 10).is_empty());
    engine2.shutdown();
}

#[test]
fn index_data_dir_inside_root_is_auto_excluded() {
    let tmp = TempDir::new("selfdata");
    let root = tmp.path().join("root");
    // data_dir 位于被索引根之内，模拟 %LOCALAPPDATA%\Craftools\index 位于 C:\ 之下
    let data = root.join("CraftoolsData").join("index");
    write_file(&root.join("visible.txt"), b"visible");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(engine.wait_until_ready(Duration::from_secs(20)));
    assert_eq!(engine.search("visible.txt", 10).len(), 1);
    assert!(
        engine.search("manifest.json", 10).is_empty(),
        "engine's own manifest must not be indexed"
    );
    // 数据目录本身可作为目录条目存在（与其它排除目录一致），但其内容不展开
    assert!(engine.search("folder:chunks", 10).is_empty());
    let entries = engine.stats().entries;

    // 索引自身的数据目录内写入新文件（模拟 flush 写 chunk）：watcher 忽略且不进入索引
    std::thread::sleep(Duration::from_millis(200));
    write_file(&data.join("planted_inside_data.bin"), b"self");
    std::thread::sleep(Duration::from_millis(700));
    assert!(engine.search("planted_inside_data", 10).is_empty());
    assert_eq!(engine.stats().entries, entries);
    engine.shutdown();

    let engine2 = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    assert!(engine2.stats().ready);
    assert_eq!(engine2.stats().entries, entries);
    assert!(engine2.search("planted_inside_data", 10).is_empty());
    engine2.shutdown();
}

#[test]
fn pinyin_multi_keyword_and_fuzzy_queries_match_built_snapshot_entries() {
    let tmp = TempDir::new("smart");
    let root = tmp.path().join("root");
    let data = tmp.path().join("data");
    write_file(&root.join("年度报告.docx"), b"a");
    write_file(&root.join("深度报告.md"), b"b");
    write_file(&root.join("重庆火锅.txt"), b"c");
    write_file(&root.join("我的文档.txt"), b"d");
    write_file(&root.join("Windows PowerShell.lnk"), b"e");
    write_file(&root.join("report.pdf"), b"f");

    let engine = SearchEngine::open(opts_for(&root, &data, vec![])).unwrap();
    engine.start();
    assert!(
        engine.wait_until_ready(Duration::from_secs(30)),
        "build did not finish: {:?}",
        engine.stats()
    );

    // 拼音首字母、全拼与中间起始都命中中文名
    assert_eq!(names(&engine.search("ndbg", 10)), vec!["年度报告.docx"]);
    assert_eq!(names(&engine.search("niandubaogao", 10)), vec!["年度报告.docx"]);
    assert_eq!(names(&engine.search("wd", 10)), vec!["我的文档.txt"]);
    let both_reports = names(&engine.search("bg", 10));
    assert!(both_reports.contains(&"年度报告.docx".to_string()), "{both_reports:?}");
    assert!(both_reports.contains(&"深度报告.md".to_string()), "{both_reports:?}");
    // 多音字任意常见读音可命中
    assert_eq!(names(&engine.search("cqhg", 10)), vec!["重庆火锅.txt"]);

    // 空格分割多关键字 AND，顺序无关；任一关键字缺失即不命中
    assert_eq!(names(&engine.search("报告 docx", 10)), vec!["年度报告.docx"]);
    assert_eq!(names(&engine.search("docx 报告", 10)), vec!["年度报告.docx"]);
    assert!(engine.search("报告 pdf", 10).is_empty());
    assert_eq!(names(&engine.search("ndbg docx", 10)), vec!["年度报告.docx"]);

    // 模糊子序列与单字符容错补位
    assert_eq!(names(&engine.search("pwsh", 10)), vec!["Windows PowerShell.lnk"]);
    assert_eq!(names(&engine.search("reprot", 10)), vec!["report.pdf"]);
    assert_eq!(names(&engine.search("repot", 10)), vec!["report.pdf"]);

    // 引号短语保持字面量，不启用拼音/模糊
    assert!(engine.search("\"ndbg\"", 10).is_empty());
    assert!(engine.search("\"reprot\"", 10).is_empty());

    engine.shutdown();

    // mmap 重载后结果一致
    let reopened = SearchEngine::open_existing(&data).unwrap();
    assert_eq!(names(&reopened.search("ndbg docx", 10)), vec!["年度报告.docx"]);
    assert_eq!(names(&reopened.search("pwsh", 10)), vec!["Windows PowerShell.lnk"]);
    reopened.shutdown();
}
