//! 把应用图标与版本信息资源编进可执行文件（资源 ID 1，供托盘与窗口图标运行时加载）。
//!
//! 不引入额外的 crate：直接调用本机 Windows SDK 自带的 `rc.exe` 编译 `.rc`，
//! 再通过 `cargo:rustc-link-arg-bins` 把生成的 `.res` 交给 MSVC 链接器。
//! 找不到 SDK 或编译失败时只打印警告并跳过，避免非 Windows / 精简环境无法编译。

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    // 1) 优先使用显式环境变量。
    if let Ok(rc) = std::env::var("RC_EXE") {
        let p = PathBuf::from(rc);
        if p.is_file() {
            return Some(p);
        }
    }
    // 2) 从 Windows SDK 默认安装位置挑选最新版本。
    let kits = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"))
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut candidates: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&kits).ok()?.flatten() {
        let ver = entry.file_name().to_string_lossy().to_string();
        let parts: Vec<u32> = ver.split('.').filter_map(|p| p.parse().ok()).collect();
        if parts.len() >= 3 {
            let rc = entry.path().join("x64").join("rc.exe");
            if rc.is_file() {
                candidates.push((parts, rc));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().next().map(|(_, p)| p)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icons/craftools.ico");

    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let ico = manifest_dir
        .join("..")
        .join("..")
        .join("assets")
        .join("icons")
        .join("craftools.ico");
    if !ico.is_file() {
        println!("cargo:warning=未找到图标文件 {}，跳过资源编译", ico.display());
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=未找到 Windows SDK rc.exe，跳过图标资源编译");
        return;
    };

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let nums: Vec<u32> = version
        .split('.')
        .map(|p| p.trim_matches(|c: char| !c.is_ascii_digit()).parse().unwrap_or(0))
        .collect();
    let (a, b, c, d) = (
        *nums.first().unwrap_or(&0),
        *nums.get(1).unwrap_or(&0),
        *nums.get(2).unwrap_or(&0),
        *nums.get(3).unwrap_or(&0),
    );
    let ico_escaped = ico.display().to_string().replace('\\', "\\\\");
    let rc_text = format!(
        r#"1 ICON "{ico_escaped}"

1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "TopUtils\0"
      VALUE "FileDescription", "Craftools · TopUtils\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "InternalName", "Craftools\0"
      VALUE "LegalCopyright", "MIT License\0"
      VALUE "OriginalFilename", "Craftools.exe\0"
      VALUE "ProductName", "Craftools\0"
      VALUE "ProductVersion", "{version}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let rc_path = out_dir.join("craftools-resource.rc");
    let res_path = out_dir.join("craftools-resource.res");
    if std::fs::write(&rc_path, rc_text).is_err() {
        return;
    }
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() && res_path.is_file() => {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok(s) => println!("cargo:warning=rc.exe 编译图标资源失败: {s}"),
        Err(e) => println!("cargo:warning=无法运行 rc.exe: {e}"),
    }
    let _ = Path::new(&res_path);
}
