use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    embed_resource::compile("assets/resource.rc");

    // 构建 payload_ime（固定 release：debug 主程序同样内嵌 release payload）。
    // 嵌套调 cargo 必须用独立 target 目录——外层构建持有本 target 的文件锁，
    // 同目录会死锁。产物路径经 IMECOMP_DLL 传给 ime_comp.rs 的 include_bytes!，
    // 构建失败直接 panic 让主构建报错，不静默跳过。
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let payload_manifest = manifest_dir.join("payload_ime").join("Cargo.toml");
    let payload_target = manifest_dir.join("target").join("imecomp");

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--release")
        .arg("--manifest-path")
        .arg(&payload_manifest);
    // 清掉外层注入的 CARGO_* 变量，避免嵌套 cargo 被外层构建参数干扰
    for (k, _) in env::vars_os().collect::<Vec<_>>() {
        if k.to_string_lossy().starts_with("CARGO_") {
            env::remove_var(&k);
        }
    }
    cmd.env("CARGO_TARGET_DIR", &payload_target);

    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("起不来嵌套 cargo：{e}"));
    assert!(status.success(), "payload_ime 构建失败");
    // 产物存在性不再 assert：路径写错时 include_bytes! 编译期自己会报错
    let dll = payload_target.join("release").join("payload_ime.dll");

    println!("cargo:rustc-env=IMECOMP_DLL={}", dll.display());
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("payload_ime").join("src").display()
    );
    println!("cargo:rerun-if-changed={}", payload_manifest.display());
}
