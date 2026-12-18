#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::path::PathBuf;

fn main() {
    tauri_build::build();

    // ─── macOS Apple Silicon: 为最终链接补 Clang compiler-rt ───
    //
    // 背景：ort-sys 2.0.0-rc.15 预编译的 ONNX Runtime (CoreML EP) 静态库中,
    // host_utils.mm.o / model.mm.o 调用了 `__builtin_available(...)`,
    // 编译后生成对 `___isPlatformVersionAtLeast` 的外部引用。
    //
    // 该符号由 Clang compiler-rt (`libclang_rt.osx.a`) 提供。Rust 默认链接
    // 自身的 `libcompiler_builtins.rlib`, 但它**不包含**此 Apple 平台特有符号;
    // 当 rustc 以 `-nodefaultlibs` 驱动 clang 做最终链接时, compiler-rt 的
    // libclang_rt.osx.a 不会被自动加入, 于是报:
    //   Undefined symbols for architecture arm64:
    //     "___isPlatformVersionAtLeast", referenced from: ...
    //
    // 修复：在 build.rs 里用 `cargo:rustc-link-search` / `cargo:rustc-link-lib`
    // 把 libclang_rt.osx.a 注入最终链接。路径用 `xcrun` 动态解析,
    // 兼容不同的 Xcode / Command Line Tools 版本, 也兼容 GitHub Actions macos-15。
    //
    // 仅作用于 aarch64-apple-darwin (macOS Apple Silicon) 目标。
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        link_compiler_rt_if_needed();
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn link_compiler_rt_if_needed() {
    // 只在最终为 aarch64-apple-darwin 构建时注入（避免交叉编译时误加）
    let target = std::env::var("TARGET").unwrap_or_default();
    if target != "aarch64-apple-darwin" {
        return;
    }

    // 定位 libclang_rt.osx.a（候选路径见 find_compiler_rt_candidates）：
    //   1. `clang -print-resource-dir`（标准方式）
    //   2. `xcrun --find clang` 上溯
    //   3. 硬编码 CLT / Xcode 回退路径
    let candidates = find_compiler_rt_candidates();
    for dir in &candidates {
        let lib = dir.join("libclang_rt.osx.a");
        if lib.exists() {
            println!("cargo:rustc-link-search=native={}", dir.display());
            // `-lclang_rt.osx` 对应 libclang_rt.osx.a
            println!("cargo:rustc-link-lib=static=clang_rt.osx");
            println!(
                "cargo:warning=[build.rs] linked compiler-rt from {} to resolve ___isPlatformVersionAtLeast",
                lib.display()
            );
            return;
        }
    }

    // 找不到时不阻断构建（本地非 mac 开发机不会走到这里；mac 本机正常都有）
    println!(
        "cargo:warning=[build.rs] libclang_rt.osx.a not found in any candidate path; if you hit Undefined symbol ___isPlatformVersionAtLeast, install Xcode Command Line Tools"
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn find_compiler_rt_candidates() -> Vec<PathBuf> {
    use std::process::Command;

    let mut v = Vec::new();

    // 1. 首选：`clang -print-resource-dir` 直接给出 <prefix>/lib/clang/<version>，
    //    这是 compiler-rt 所在目录的**标准**查询方式，不依赖安装布局猜测。
    //    libclang_rt.osx.a 位于 <resource_dir>/lib/darwin/。
    if let Ok(out) = Command::new("xcrun")
        .args(["clang", "-print-resource-dir"])
        .output()
    {
        if out.status.success() {
            if let Ok(s) = String::from_utf8(out.stdout) {
                let resource_dir = PathBuf::from(s.trim());
                let darwin = resource_dir.join("lib").join("darwin");
                if darwin.join("libclang_rt.osx.a").exists() {
                    v.push(darwin);
                }
            }
        }
    }

    // 2. 回退：通过 xcrun 找到 clang，向上遍历到 lib/clang/<ver>/lib/darwin
    if let Ok(out) = Command::new("xcrun").args(["--find", "clang"]).output() {
        if out.status.success() {
            if let Ok(path) = String::from_utf8(out.stdout) {
                let clang_path = PathBuf::from(path.trim());
                // clang_path = /Library/Developer/CommandLineTools/usr/bin/clang
                //           或 /Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin/clang
                if let Some(usr_bin) = clang_path.parent() {
                    // usr/bin -> usr
                    if let Some(usr) = usr_bin.parent() {
                        // usr/lib/clang/*/lib/darwin
                        let clang_lib = usr.join("lib").join("clang");
                        push_darwin_dirs(&clang_lib, &mut v);
                    }
                }
            }
        }
    }

    // 3. 硬编码回退路径（GitHub Actions macos-15 runner 用 CLT）
    let fallbacks = [
        "/Library/Developer/CommandLineTools/usr/lib/clang",
        "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/lib/clang",
    ];
    for fb in fallbacks {
        push_darwin_dirs(&PathBuf::from(fb), &mut v);
    }

    v
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn push_darwin_dirs(clang_lib_root: &std::path::Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(clang_lib_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let darwin = p.join("lib").join("darwin");
                if darwin.is_dir() {
                    out.push(darwin);
                }
            }
        }
    }
}
