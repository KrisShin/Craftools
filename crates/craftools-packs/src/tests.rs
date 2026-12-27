//! craftools-packs 单元测试：全部使用本地临时目录与本地 zip，不访问网络。

use super::*;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// 每个测试独立的临时目录，Drop 时清理。
struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "craftools-packs-test-{}-{}-{}",
            std::process::id(),
            tag,
            seq
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join<P: AsRef<Path>>(&self, rel: P) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 用 `zip` 写一个测试用压缩包。
fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let opts = zip::write::FileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
}

fn sha_of(path: &Path) -> String {
    download::sha256_file(path, None).unwrap()
}

fn local_url(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn base_entry(id: &str, version: &str, urls: Vec<String>, sha: &str) -> PackManifestEntry {
    PackManifestEntry {
        id: id.to_owned(),
        name: format!("测试包 {id}"),
        description: format!("{id} 测试描述"),
        kind: "test".to_owned(),
        version: version.to_owned(),
        size_bytes: 0,
        sha256: sha.to_owned(),
        urls,
        depends_on: Vec::new(),
        requires_elevation: false,
    }
}

fn manifest_of(packs: Vec<PackManifestEntry>) -> PackManifest {
    PackManifest { schema: 1, packs }
}

fn read_state_json(root: &Path) -> serde_json::Value {
    let text = fs::read_to_string(root.join("state.json")).expect("state.json 应存在");
    serde_json::from_str(&text).expect("state.json 应为合法 JSON")
}

fn assert_clean_tmp(root: &Path) {
    assert!(
        !root.join("state.json.tmp").exists(),
        "state.json.tmp 不应残留"
    );
    let tmp_dir = root.join(".tmp");
    if tmp_dir.exists() {
        let leftovers: Vec<_> = fs::read_dir(&tmp_dir).unwrap().flatten().collect();
        assert!(leftovers.is_empty(), "临时下载目录应被清理: {leftovers:?}");
    }
}

fn assert_valid_progress(values: &[f32]) {
    assert!(!values.is_empty(), "进度回调应至少被调用一次");
    let mut prev = 0.0f32;
    for &v in values {
        assert!(v.is_finite(), "进度必须是有限值: {v}");
        assert!((0.0..=1.0).contains(&v), "进度越界: {v}");
        assert!(v + 1e-6 >= prev, "进度不应回退: {prev} -> {v}");
        prev = v;
    }
    assert!(
        (prev - 1.0).abs() < 1e-6,
        "成功结束时进度应为 1.0，实际 {prev}"
    );
}

#[test]
fn manager_is_send_sync_and_clone() {
    fn assert_send_sync<T: Send + Sync + Clone>() {}
    assert_send_sync::<PackManager>();
}

#[test]
fn local_install_persists_and_reloads() {
    let tmp = TestDir::new("basic");
    let zip_path = tmp.join("demo.zip");
    let payload: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    make_zip(
        &zip_path,
        &[
            ("hello.txt", b"hello craftools"),
            ("sub/data.bin", &payload[..]),
        ],
    );
    let sha = sha_of(&zip_path);
    let root = tmp.join("packs");
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &sha);

    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));
    assert!(mgr.root_dir().is_dir());
    assert_eq!(mgr.status("demo"), InstallStatus::NotInstalled);
    assert_eq!(mgr.status("unknown"), InstallStatus::NotInstalled);
    assert_eq!(mgr.manifest().packs.len(), 1);
    assert_eq!(mgr.entry("demo").unwrap().version, "1.0.0");

    let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let progress: Box<dyn Fn(f32) + Send> = Box::new(move |p| {
        seen_cb.lock().unwrap().push(p);
    });
    let installed = mgr.install_blocking("demo", Some(progress)).unwrap();

    // 返回的安装目录与内容
    let expected_dir = root.join("demo").join("1.0.0");
    assert_eq!(installed, expected_dir);
    assert_eq!(
        fs::read_to_string(expected_dir.join("hello.txt")).unwrap(),
        "hello craftools"
    );
    assert_eq!(fs::read(expected_dir.join("sub").join("data.bin")).unwrap(), payload);
    assert!(!root.join("demo").join("1.0.0.tmp").exists());

    // 进度回调
    let seen = seen.lock().unwrap().clone();
    assert_valid_progress(&seen);

    // 状态（size_bytes 为实际解压字节数）
    let expected_size = "hello craftools".len() as u64 + payload.len() as u64;
    assert_eq!(
        mgr.status("demo"),
        InstallStatus::Installed {
            version: "1.0.0".to_owned(),
            path: expected_dir.clone(),
            size_bytes: expected_size,
        }
    );

    // state.json 落盘
    let state = read_state_json(&root);
    assert_eq!(state["schema"], 1);
    let rec = &state["installed"]["demo"];
    assert_eq!(rec["id"], "demo");
    assert_eq!(rec["version"], "1.0.0");
    assert_eq!(rec["path"], expected_dir.to_string_lossy().as_ref());
    assert_eq!(rec["size_bytes"], expected_size);
    assert!(rec["installed_at"].as_u64().unwrap() > 0);
    assert_clean_tmp(&root);

    // 幂等：再次安装直接返回现有路径（即便清单里的 url/sha 变了也不应重新下载）
    let mut changed = entry.clone();
    changed.urls = Vec::new();
    changed.sha256 = "f".repeat(64);
    let mgr_changed = PackManager::new(root.clone(), manifest_of(vec![changed]));
    assert_eq!(mgr_changed.install_blocking("demo", None).unwrap(), expected_dir);
    assert_eq!(
        fs::read_to_string(expected_dir.join("hello.txt")).unwrap(),
        "hello craftools"
    );

    // 重新构造管理器（同 root）后仍为 Installed
    let mgr2 = PackManager::new(root.clone(), manifest_of(vec![entry]));
    assert_eq!(
        mgr2.status("demo"),
        InstallStatus::Installed {
            version: "1.0.0".to_owned(),
            path: expected_dir,
            size_bytes: expected_size,
        }
    );
    assert_clean_tmp(&root);
}

#[test]
fn sha256_mismatch_is_rejected_without_installing() {
    let tmp = TestDir::new("badsha");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("hello.txt", b"content")]);
    let wrong_sha = "f".repeat(64);
    assert_ne!(sha_of(&zip_path), wrong_sha);

    let root = tmp.join("packs");
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &wrong_sha);
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));

    let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let err = mgr
        .install_blocking(
            "demo",
            Some(Box::new(move |p| seen_cb.lock().unwrap().push(p))),
        )
        .unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("SHA-256"), "错误信息应说明校验失败: {msg}");

    // 不安装、目录不存在、状态不是 Installed
    assert!(!root.join("demo").exists());
    assert!(!root.join("demo").join("1.0.0").exists());
    match mgr.status("demo") {
        InstallStatus::Failed { error } => assert!(error.contains("SHA-256")),
        other => panic!("状态应为 Failed，实际 {other:?}"),
    }
    // 临时文件已清理，state.json 未记录安装
    assert_clean_tmp(&root);
    if root.join("state.json").exists() {
        let state = read_state_json(&root);
        assert!(state["installed"].get("demo").is_none());
    }
    // 进度不应到达 1.0
    let last = *seen.lock().unwrap().last().unwrap();
    assert!(last < 1.0, "失败时进度不应到 1.0，实际 {last}");

    // 大写 SHA-256 应被接受（不区分大小写）
    let entry_upper = base_entry(
        "demo",
        "1.0.0",
        vec![local_url(&zip_path)],
        &sha_of(&zip_path).to_uppercase(),
    );
    let mgr_up = PackManager::new(root.clone(), manifest_of(vec![entry_upper]));
    let path = mgr_up.install_blocking("demo", None).unwrap();
    assert_eq!(fs::read_to_string(path.join("hello.txt")).unwrap(), "content");
}

#[test]
fn install_from_file_works_offline() {
    let tmp = TestDir::new("offline");
    let zip_path = tmp.join("offline.zip");
    make_zip(&zip_path, &[("model.bin", &[1u8, 2, 3, 4][..]), ("readme.txt", b"offline pack")]);
    let sha = sha_of(&zip_path);
    let root = tmp.join("packs");

    // 清单里没有任何 URL，只能离线导入
    let entry = base_entry("offline", "2.1.0", Vec::new(), &sha);
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry]));

    let path = mgr.install_from_file("offline", &zip_path).unwrap();
    let expected_dir = root.join("offline").join("2.1.0");
    assert_eq!(path, expected_dir);
    assert_eq!(fs::read(expected_dir.join("model.bin")).unwrap(), vec![1, 2, 3, 4]);
    assert_eq!(
        fs::read_to_string(expected_dir.join("readme.txt")).unwrap(),
        "offline pack"
    );
    assert_eq!(
        mgr.status("offline"),
        InstallStatus::Installed {
            version: "2.1.0".to_owned(),
            path: expected_dir.clone(),
            size_bytes: 4 + 12,
        }
    );
    assert_eq!(read_state_json(&root)["installed"]["offline"]["version"], "2.1.0");
    assert_clean_tmp(&root);

    // 相同版本重复导入：幂等返回现有路径
    assert_eq!(mgr.install_from_file("offline", &zip_path).unwrap(), expected_dir);

    // 离线导入同样校验 SHA-256
    let mut bad = base_entry("badimport", "1.0.0", Vec::new(), &"0".repeat(64));
    bad.sha256 = if sha == "0".repeat(64) { "1".repeat(64) } else { "0".repeat(64) };
    let mgr_bad = PackManager::new(root.clone(), manifest_of(vec![bad]));
    let err = mgr_bad.install_from_file("badimport", &zip_path).unwrap_err();
    assert!(format!("{err:#}").contains("SHA-256"));
    assert!(!root.join("badimport").exists());
    assert!(matches!(mgr_bad.status("badimport"), InstallStatus::Failed { .. }));

    // 不存在的文件给出明确错误
    let err = mgr
        .install_from_file("offline", &tmp.join("does-not-exist.zip"))
        .unwrap_err();
    let _ = format!("{err:#}");
}

#[test]
fn dependencies_are_installed_first() {
    let tmp = TestDir::new("deps");
    let rt_zip = tmp.join("rt.zip");
    make_zip(&rt_zip, &[("runtime/ort.dll", b"fake runtime dll")]);
    let model_zip = tmp.join("model.zip");
    make_zip(&model_zip, &[("model/ocr.onnx", b"fake ocr model")]);

    let rt = base_entry("onnxruntime-cpu", "1.20.1", vec![local_url(&rt_zip)], &sha_of(&rt_zip));
    let mut model = base_entry("ppocr-mobile", "6.0.0", vec![local_url(&model_zip)], &sha_of(&model_zip));
    model.depends_on = vec!["onnxruntime-cpu".to_owned()];

    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![rt.clone(), model.clone()]));
    assert_eq!(mgr.status("ppocr-mobile"), InstallStatus::NotInstalled);
    assert_eq!(mgr.status("onnxruntime-cpu"), InstallStatus::NotInstalled);

    let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let model_dir = mgr
        .install_blocking(
            "ppocr-mobile",
            Some(Box::new(move |p| seen_cb.lock().unwrap().push(p))),
        )
        .unwrap();

    // 依赖被自动安装，且先于模型完成
    assert_eq!(model_dir, root.join("ppocr-mobile").join("6.0.0"));
    let rt_dir = root.join("onnxruntime-cpu").join("1.20.1");
    assert!(rt_dir.join("runtime").join("ort.dll").is_file());
    assert_eq!(fs::read_to_string(model_dir.join("model").join("ocr.onnx")).unwrap(), "fake ocr model");
    assert!(matches!(mgr.status("onnxruntime-cpu"), InstallStatus::Installed { .. }));
    assert!(matches!(mgr.status("ppocr-mobile"), InstallStatus::Installed { .. }));
    assert_valid_progress(&seen.lock().unwrap());

    let state = read_state_json(&root);
    assert_eq!(state["installed"]["onnxruntime-cpu"]["version"], "1.20.1");
    assert_eq!(state["installed"]["ppocr-mobile"]["version"], "6.0.0");

    // 卸载模型不影响依赖；再安装模型时发现依赖缺失会自动补装
    mgr.uninstall("ppocr-mobile").unwrap();
    assert_eq!(mgr.status("ppocr-mobile"), InstallStatus::NotInstalled);
    assert!(matches!(mgr.status("onnxruntime-cpu"), InstallStatus::Installed { .. }));
    mgr.uninstall("onnxruntime-cpu").unwrap();
    assert_eq!(mgr.status("onnxruntime-cpu"), InstallStatus::NotInstalled);

    let model_dir2 = mgr.install_blocking("ppocr-mobile", None).unwrap();
    assert_eq!(model_dir2, root.join("ppocr-mobile").join("6.0.0"));
    assert!(matches!(mgr.status("onnxruntime-cpu"), InstallStatus::Installed { .. }));
    assert!(rt_dir.join("runtime").join("ort.dll").is_file());

    // 已安装后再调用（依赖完整）走幂等路径
    assert_eq!(mgr.install_blocking("ppocr-mobile", None).unwrap(), model_dir);

    // 清单升级依赖版本后：已安装的模型走慢路径（幂等返回），但会把依赖重装为新版本
    let rt2_zip = tmp.join("rt2.zip");
    make_zip(&rt2_zip, &[("runtime/ort.dll", b"fake runtime dll v2")]);
    let rt2 = base_entry("onnxruntime-cpu", "1.21.0", vec![local_url(&rt2_zip)], &sha_of(&rt2_zip));
    let mgr2 = PackManager::new(root.clone(), manifest_of(vec![rt2, model.clone()]));
    assert_eq!(
        mgr2.status("onnxruntime-cpu"),
        InstallStatus::Installed {
            version: "1.20.1".to_owned(),
            path: rt_dir.clone(),
            size_bytes: 16,
        }
    );
    let model_dir3 = mgr2.install_blocking("ppocr-mobile", None).unwrap();
    assert_eq!(model_dir3, model_dir2, "模型本身已是最新版本，应幂等返回现有路径");
    let rt2_dir = root.join("onnxruntime-cpu").join("1.21.0");
    assert_eq!(
        fs::read_to_string(rt2_dir.join("runtime").join("ort.dll")).unwrap(),
        "fake runtime dll v2"
    );
    assert!(!rt_dir.exists(), "旧版本目录应被清理");
    assert_eq!(
        read_state_json(&root)["installed"]["onnxruntime-cpu"]["version"],
        "1.21.0"
    );
    assert_eq!(
        read_state_json(&root)["installed"]["ppocr-mobile"]["version"],
        "6.0.0"
    );
}

#[test]
fn cyclic_dependency_is_detected() {
    let tmp = TestDir::new("cycle");
    let za = tmp.join("a.zip");
    let zb = tmp.join("b.zip");
    let zc = tmp.join("c.zip");
    make_zip(&za, &[("a.txt", b"a")]);
    make_zip(&zb, &[("b.txt", b"b")]);
    make_zip(&zc, &[("c.txt", b"c")]);

    let mut a = base_entry("pack-a", "1.0.0", vec![local_url(&za)], &sha_of(&za));
    a.depends_on = vec!["pack-b".to_owned()];
    let mut b = base_entry("pack-b", "1.0.0", vec![local_url(&zb)], &sha_of(&zb));
    b.depends_on = vec!["pack-a".to_owned()];
    let c = base_entry("pack-c", "1.0.0", vec![local_url(&zc)], &sha_of(&zc));

    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![a.clone(), b.clone(), c]));
    let err = mgr.install_blocking("pack-a", None).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("循环依赖"), "应报告循环依赖: {msg}");

    for id in ["pack-a", "pack-b"] {
        assert!(!matches!(mgr.status(id), InstallStatus::Installed { .. }));
        assert!(!root.join(id).exists());
    }
    assert_clean_tmp(&root);

    // 占用已释放：其他包仍可正常安装
    let c_dir = mgr.install_blocking("pack-c", None).unwrap();
    assert!(c_dir.join("c.txt").is_file());

    // 自依赖同样被检测
    let mut self_dep = base_entry("pack-self", "1.0.0", vec![local_url(&zc)], &sha_of(&zc));
    self_dep.depends_on = vec!["pack-self".to_owned()];
    let mgr_self = PackManager::new(root.clone(), manifest_of(vec![self_dep]));
    let err = mgr_self.install_blocking("pack-self", None).unwrap_err();
    assert!(format!("{err:#}").contains("循环依赖"));
}

#[test]
fn requires_elevation_is_rejected() {
    let tmp = TestDir::new("elev");
    let zip_path = tmp.join("e.zip");
    make_zip(&zip_path, &[("x.txt", b"x")]);
    let mut entry = base_entry("elevated", "1.0.0", vec![local_url(&zip_path)], &sha_of(&zip_path));
    entry.requires_elevation = true;

    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry]));

    let err = mgr.install_blocking("elevated", None).unwrap_err();
    assert!(format!("{err:#}").contains("管理员权限"));
    assert_eq!(mgr.status("elevated"), InstallStatus::NotInstalled);
    assert!(!root.join("elevated").exists());

    let err = mgr.install_async("elevated").unwrap_err();
    assert!(format!("{err:#}").contains("管理员权限"));
    assert_eq!(mgr.status("elevated"), InstallStatus::NotInstalled);
}

#[test]
fn uninstall_removes_files_and_updates_state() {
    let tmp = TestDir::new("uninstall");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("a/b/c.txt", b"nested")]);
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &sha_of(&zip_path));
    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));

    let dir = mgr.install_blocking("demo", None).unwrap();
    assert!(dir.is_dir());

    mgr.uninstall("demo").unwrap();
    assert!(!root.join("demo").exists(), "卸载后组件包目录应被删除");
    assert_eq!(mgr.status("demo"), InstallStatus::NotInstalled);
    let state = read_state_json(&root);
    assert!(state["installed"].get("demo").is_none());

    // 幂等：重复卸载 / 卸载未安装的 id 都返回 Ok
    mgr.uninstall("demo").unwrap();
    mgr.uninstall("never-installed").unwrap();

    // 重建管理器后仍为 NotInstalled，且可重新安装
    let mgr2 = PackManager::new(root.clone(), manifest_of(vec![entry]));
    assert_eq!(mgr2.status("demo"), InstallStatus::NotInstalled);
    let dir = mgr2.install_blocking("demo", None).unwrap();
    assert!(dir.join("a").join("b").join("c.txt").is_file());

    // 非法 id 拒绝（防止误删 root 之外的路径）
    assert!(mgr2.uninstall("../escape").is_err());
    assert!(mgr2.uninstall("").is_err());
}

#[test]
fn zip_slip_entries_are_rejected() {
    let tmp = TestDir::new("zipslip");
    let root = tmp.join("packs");
    type ZipCase<'a> = (&'a str, &'a [(&'a str, &'a [u8])]);
    let cases: [ZipCase; 4] = [
        ("slip1", &[("../evil.txt", b"evil"), ("ok.txt", b"ok")]),
        ("slip2", &[("/abs_evil.txt", b"evil")]),
        ("slip3", &[("a/../../evil3.txt", b"evil")]),
        ("slip4", &[("..\\evil4.txt", b"evil")]),
    ];
    let mut entries = Vec::new();
    for (i, (id, files)) in cases.iter().enumerate() {
        let zip_path = tmp.join(format!("slip{i}.zip"));
        make_zip(&zip_path, files);
        entries.push(base_entry(id, "1.0.0", vec![local_url(&zip_path)], &sha_of(&zip_path)));
    }
    let mgr = PackManager::new(root.clone(), manifest_of(entries));

    for (id, _) in cases.iter() {
        let err = mgr.install_blocking(id, None).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("不安全"), "{id} 应因路径穿越被拒绝: {msg}");
        assert!(!root.join(id).exists(), "{id} 不应留下安装目录或暂存目录");
        assert!(matches!(mgr.status(id), InstallStatus::Failed { .. }));
    }

    // 目标位置与祖先目录都不应出现 evil 文件
    assert!(!tmp.join("evil.txt").exists());
    assert!(!root.join("evil.txt").exists());
    assert!(!tmp.join("abs_evil.txt").exists());
    assert!(!tmp.join("evil3.txt").exists());
    assert!(!tmp.join("evil4.txt").exists());
    assert_clean_tmp(&root);
}

#[test]
fn install_async_completes_and_updates_status() {
    let tmp = TestDir::new("async");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("data.txt", b"async payload")]);
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &sha_of(&zip_path));
    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));

    // 未知 id 同步返回 Err
    assert!(mgr.install_async("nope").is_err());
    assert_eq!(mgr.status("nope"), InstallStatus::NotInstalled);

    mgr.install_async("demo").unwrap();
    // 立即查询应为进行中或已完成
    match mgr.status("demo") {
        InstallStatus::Downloading { .. } | InstallStatus::Installed { .. } => {}
        other => panic!("异步安装启动后状态异常: {other:?}"),
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match mgr.status("demo") {
            InstallStatus::Installed { .. } => break,
            InstallStatus::Failed { error } => panic!("异步安装失败: {error}"),
            other => {
                assert!(
                    Instant::now() < deadline,
                    "等待异步安装超时，当前状态: {other:?}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    let expected_dir = root.join("demo").join("1.0.0");
    assert_eq!(
        fs::read_to_string(expected_dir.join("data.txt")).unwrap(),
        "async payload"
    );
    assert_eq!(
        mgr.status("demo"),
        InstallStatus::Installed {
            version: "1.0.0".to_owned(),
            path: expected_dir.clone(),
            size_bytes: 13,
        }
    );
    assert_eq!(read_state_json(&root)["installed"]["demo"]["version"], "1.0.0");
    assert_clean_tmp(&root);

    // 已安装后再次 install_async 直接 Ok，不改变状态
    mgr.install_async("demo").unwrap();
    assert!(matches!(mgr.status("demo"), InstallStatus::Installed { .. }));

    // 重建管理器确认落盘
    let mgr2 = PackManager::new(root.clone(), manifest_of(vec![entry]));
    assert!(matches!(mgr2.status("demo"), InstallStatus::Installed { .. }));
}

#[test]
fn install_async_failure_sets_failed_status() {
    let tmp = TestDir::new("asyncfail");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("data.txt", b"payload")]);
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &"a".repeat(64));
    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry]));

    mgr.install_async("demo").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match mgr.status("demo") {
            InstallStatus::Failed { error } => {
                assert!(error.contains("SHA-256"), "错误应提到校验失败: {error}");
                break;
            }
            InstallStatus::Installed { .. } => panic!("错误 sha 不应安装成功"),
            other => {
                assert!(Instant::now() < deadline, "等待失败状态超时: {other:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    assert!(!root.join("demo").exists());
    assert_clean_tmp(&root);
}

#[test]
fn file_url_and_mirror_fallback() {
    let tmp = TestDir::new("fileurl");
    let zip_path = tmp.join("my pack.zip");
    make_zip(&zip_path, &[("hello.txt", b"from file url")]);

    // 构造 file:///C:/.../my%20pack.zip
    let url = format!(
        "file:///{}",
        local_url(&zip_path).replace('\\', "/").replace(' ', "%20")
    );
    assert_eq!(
        download::classify(&url).unwrap(),
        download::Source::Local(zip_path.clone())
    );

    // 第一个来源不存在，应自动回退到第二个 file:// 来源
    let missing = local_url(&tmp.join("missing.zip"));
    let entry = base_entry("demo", "1.0.0", vec![missing, url], &sha_of(&zip_path));
    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));
    let dir = mgr.install_blocking("demo", None).unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("hello.txt")).unwrap(),
        "from file url"
    );

    // 只给不支持的协议 / 不存在的本地路径 → 明确报错
    let bad = base_entry("bad", "1.0.0", vec!["ftp://example.com/x.zip".to_owned()], &sha_of(&zip_path));
    let missing = base_entry(
        "missing",
        "1.0.0",
        vec![local_url(&tmp.join("no-such-file.zip"))],
        &sha_of(&zip_path),
    );
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry, bad, missing]));
    let e1 = mgr.install_blocking("bad", None).unwrap_err();
    assert!(format!("{e1:#}").contains("不支持"), "{e1:#}");
    let e2 = mgr.install_blocking("missing", None).unwrap_err();
    assert!(format!("{e2:#}").contains("所有下载来源均失败"), "{e2:#}");
    assert!(!root.join("bad").exists());
    assert!(!root.join("missing").exists());
    assert_clean_tmp(&root);
}

#[test]
fn state_reload_drops_records_whose_directory_is_gone() {
    let tmp = TestDir::new("stale");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("a.txt", b"a")]);
    let entry = base_entry("demo", "1.0.0", vec![local_url(&zip_path)], &sha_of(&zip_path));
    let root = tmp.join("packs");
    let mgr = PackManager::new(root.clone(), manifest_of(vec![entry.clone()]));
    let dir = mgr.install_blocking("demo", None).unwrap();
    drop(mgr);

    fs::remove_dir_all(&dir).unwrap();
    let mgr2 = PackManager::new(root.clone(), manifest_of(vec![entry]));
    assert_eq!(mgr2.status("demo"), InstallStatus::NotInstalled);

    // 可重新安装
    let dir2 = mgr2.install_blocking("demo", None).unwrap();
    assert!(dir2.join("a.txt").is_file());
    assert_eq!(
        read_state_json(&root)["installed"]["demo"]["version"],
        "1.0.0"
    );
}

#[test]
fn corrupt_state_file_is_tolerated() {
    let tmp = TestDir::new("corrupt");
    let root = tmp.join("packs");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("state.json"), b"{ not valid json !!").unwrap();
    let mgr = PackManager::new(root.clone(), manifest_of(vec![]));
    assert_eq!(mgr.status("anything"), InstallStatus::NotInstalled);

    // 写入垃圾记录也不能导致越界访问
    let evil = r#"{"schema":1,"installed":{"../escape":{"id":"../escape","version":"1.0.0","path":"C:/Windows","size_bytes":1,"installed_at":1},"ok":{"id":"ok","version":"../..","path":"C:/","size_bytes":1,"installed_at":1}}}"#;
    fs::write(root.join("state.json"), evil).unwrap();
    let mgr = PackManager::new(root.clone(), manifest_of(vec![]));
    assert_eq!(mgr.status("../escape"), InstallStatus::NotInstalled);
    assert_eq!(mgr.status("ok"), InstallStatus::NotInstalled);
}

#[test]
fn unknown_and_illegal_ids_are_rejected() {
    let tmp = TestDir::new("ids");
    let zip_path = tmp.join("demo.zip");
    make_zip(&zip_path, &[("a.txt", b"a")]);
    let sha = sha_of(&zip_path);
    let root = tmp.join("packs");

    let bad_id = base_entry("../escape", "1.0.0", vec![local_url(&zip_path)], &sha);
    let bad_ver = base_entry("good", "../1.0", vec![local_url(&zip_path)], &sha);
    let good = base_entry("good", "1.0.0", vec![local_url(&zip_path)], &sha);
    let mgr = PackManager::new(root.clone(), manifest_of(vec![bad_id, bad_ver, good]));

    assert!(mgr.install_blocking("unknown-id", None).is_err());
    assert_eq!(mgr.status("unknown-id"), InstallStatus::NotInstalled);
    assert!(mgr.install_blocking("../escape", None).is_err());
    assert!(mgr.install_blocking("good", None).is_err(), "非法 version 应被拒绝");
    assert!(!tmp.join("escape").exists());
    assert!(!root.join("good").join("1.0.0").exists() && !root.join("good").exists());
    assert!(!root.parent().unwrap().join("escape").exists());

    // 单元级：is_safe_segment
    assert!(is_safe_segment("onnxruntime-cpu"));
    assert!(is_safe_segment("ppocr-mobile"));
    assert!(is_safe_segment("1.20.1"));
    assert!(is_safe_segment("6.0.0-rc.1"));
    assert!(!is_safe_segment(""));
    assert!(!is_safe_segment("."));
    assert!(!is_safe_segment(".."));
    assert!(!is_safe_segment(".tmp"));
    assert!(!is_safe_segment("a/b"));
    assert!(!is_safe_segment("a\\b"));
    assert!(!is_safe_segment("C:evil"));
    assert!(!is_safe_segment("a..b"));
    assert!(!is_safe_segment("name."));
    assert!(!is_safe_segment("name "));
    assert!(!is_safe_segment(&"x".repeat(129)));
}

#[test]
fn http_download_from_loopback_server() {
    use std::io::Read as _;
    use std::net::TcpListener;

    let tmp = TestDir::new("http");
    let zip_path = tmp.join("served.zip");
    let payload: Vec<u8> = (0..4000u32).map(|i| (i % 247) as u8).collect();
    make_zip(
        &zip_path,
        &[
            ("served.bin", &payload[..]),
            ("hello.txt", b"served via http"),
        ],
    );
    let zip_bytes = fs::read(&zip_path).unwrap();
    let sha = sha_of(&zip_path);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let body = zip_bytes.clone();
    let server = std::thread::spawn(move || {
        // 处理两次请求：第一次带 Content-Length，第二次不带（未知长度，读到连接关闭）。
        for with_length in [true, false] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 2048];
            let _ = stream.read(&mut req);
            let header = if with_length {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nConnection: close\r\n\r\n"
                    .to_owned()
            };
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            let _ = stream.flush();
        }
    });

    let root = tmp.join("packs");
    let len_known = base_entry(
        "via-http",
        "1.0.0",
        vec![format!("http://{addr}/a.zip")],
        &sha,
    );
    let len_unknown = base_entry(
        "via-http-unknown-len",
        "1.0.0",
        vec![format!("http://{addr}/b.zip")],
        &sha,
    );
    let mgr = PackManager::new(root.clone(), manifest_of(vec![len_known, len_unknown]));

    let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let dir = mgr
        .install_blocking(
            "via-http",
            Some(Box::new(move |p| seen_cb.lock().unwrap().push(p))),
        )
        .unwrap();
    assert_eq!(fs::read(dir.join("served.bin")).unwrap(), payload);
    assert_eq!(
        fs::read_to_string(dir.join("hello.txt")).unwrap(),
        "served via http"
    );
    assert_valid_progress(&seen.lock().unwrap());

    // 未知长度同样安装成功（进度单调递增、最终到 1.0）
    let dir2 = mgr.install_blocking("via-http-unknown-len", None).unwrap();
    assert_eq!(fs::read(dir2.join("served.bin")).unwrap(), payload);
    assert!(matches!(mgr.status("via-http"), InstallStatus::Installed { .. }));
    assert!(matches!(mgr.status("via-http-unknown-len"), InstallStatus::Installed { .. }));
    server.join().unwrap();
    assert_clean_tmp(&root);
}

#[test]
fn builtin_manifest_has_expected_entries() {
    let m = PackManager::builtin_manifest();
    assert_eq!(m.schema, 1);
    assert_eq!(m.packs.len(), 3);

    let ids: Vec<&str> = m.packs.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, vec!["onnxruntime-cpu", "ppocr-mobile", "mi-gan-inpaint"]);

    let rt = m.find("onnxruntime-cpu").unwrap();
    assert_eq!(rt.kind, "runtime");
    assert_eq!(rt.name, "ONNX Runtime (CPU)");
    assert_eq!(rt.size_bytes, 4_573_700);
    assert!(rt.depends_on.is_empty());
    assert!(!rt.requires_elevation);

    let ocr = m.find("ppocr-mobile").unwrap();
    assert_eq!(ocr.kind, "ocr-model");
    assert_eq!(ocr.name, "PP-OCRv6 Mobile 模型");
    assert_eq!(ocr.depends_on, vec!["onnxruntime-cpu".to_owned()]);
    assert_eq!(ocr.size_bytes, 26_566_965);
    assert!(!ocr.requires_elevation);

    let gan = m.find("mi-gan-inpaint").unwrap();
    assert_eq!(gan.kind, "model");
    assert_eq!(gan.name, "MI-GAN 图像修补模型");
    assert_eq!(gan.size_bytes, 24_523_466);
    assert!(gan.depends_on.is_empty());
    assert!(!gan.requires_elevation);

    for p in &m.packs {
        assert!(is_safe_segment(&p.id), "id 必须可作目录名: {}", p.id);
        assert!(is_safe_segment(&p.version), "version 必须可作目录名: {}", p.version);
        assert_eq!(p.sha256.len(), 64, "sha256 应为 64 位十六进制");
        assert!(p.sha256.bytes().all(|b| b.is_ascii_hexdigit()), "sha256 格式非法");
        assert!(p.sha256.bytes().any(|b| b != b'0'), "sha256 不应是占位值");
        assert!(!p.urls.is_empty());
        assert!(
            p.urls.iter().all(|u| u.starts_with(
                "https://modelscope.cn/models/KrisShin/Craftools-Packs/resolve/master/"
            )),
            "组件包应托管在魔搭社区仓库: {:?}",
            p.urls
        );
        assert!(
            p.urls.iter().any(|u| u.ends_with(&format!("{}-{}.zip", p.id, p.version))),
            "下载地址应以组件包 id 与版本号命名: {:?}",
            p.urls
        );
    }

    // 序列化往返（manifest JSON 兼容）
    let json = serde_json::to_string(&m).unwrap();
    let parsed = PackManifest::from_json_str(&json).unwrap();
    assert_eq!(parsed.packs.len(), 3);
    assert_eq!(parsed.find("ppocr-mobile").unwrap().depends_on, vec!["onnxruntime-cpu".to_owned()]);
}

#[test]
fn bundled_packs_report_installed_skip_downloads_and_cannot_be_uninstalled() {
    let tmp = TestDir::new("bundled");
    let root = tmp.join("packs");
    let bundled = tmp.join("msix/Packs");
    let bundled_dir = bundled.join("demo").join("1.0.0");
    fs::create_dir_all(&bundled_dir).unwrap();
    fs::write(bundled_dir.join("data.txt"), b"builtin data").unwrap();

    let entry = base_entry(
        "demo",
        "1.0.0",
        vec![tmp.join("would-download.zip").to_string_lossy().into_owned()],
        &"a".repeat(64),
    );
    let mgr = PackManager::new_with_bundled(
        root.clone(),
        manifest_of(vec![entry]),
        Some(bundled.clone()),
    );

    assert!(mgr.is_bundled("demo"));
    assert_eq!(
        mgr.status("demo"),
        InstallStatus::Installed {
            version: "1.0.0".to_owned(),
            path: bundled_dir.clone(),
            size_bytes: 12,
        }
    );

    mgr.install_async("demo").unwrap();
    assert_eq!(mgr.install_blocking("demo", None).unwrap(), bundled_dir);
    assert!(!root.join("state.json").exists(), "内置组件不应写入用户 state.json");
    assert!(!root.join("demo").exists(), "内置组件不应复制到用户目录");

    let err = mgr.uninstall("demo").unwrap_err();
    assert!(err.to_string().contains("内置"), "卸载内置组件应被拒绝: {err}");
    assert!(bundled_dir.join("data.txt").is_file(), "卸载不得删除包内文件");
}

#[test]
fn bundled_directory_without_matching_manifest_version_is_ignored() {
    let tmp = TestDir::new("bundledmismatch");
    let bundled = tmp.join("msix/Packs");
    let old_dir = bundled.join("demo").join("0.9.0");
    fs::create_dir_all(&old_dir).unwrap();
    fs::write(old_dir.join("data.txt"), b"old").unwrap();

    let entry = base_entry("demo", "1.0.0", Vec::new(), &"a".repeat(64));
    let mgr = PackManager::new_with_bundled(
        tmp.join("packs"),
        manifest_of(vec![entry]),
        Some(bundled),
    );
    assert!(!mgr.is_bundled("demo"));
    assert_eq!(mgr.status("demo"), InstallStatus::NotInstalled);
}
