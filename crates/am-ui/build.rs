use std::path::{Path, PathBuf};
use std::process::Command;

fn collect_blp_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("无法读取 Blueprint 目录 `{}`: {e}", dir.display()));
    for entry in entries {
        let entry = entry.expect("读取目录项失败");
        let path = entry.path();
        if path.is_dir() {
            files.extend(collect_blp_files(&path));
        } else if path.extension().and_then(|s| s.to_str()) == Some("blp") {
            files.push(path);
        }
    }
    files.sort();
    files
}

fn main() {
    let out_dir = std::env::var("OUT_DIR").expect("Cargo 未设置 OUT_DIR");
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("Cargo 未设置 CARGO_MANIFEST_DIR"),
    );

    let ui_dir = manifest_dir.join("resources/ui");
    let resources_dir = manifest_dir.join("resources");
    let gresource_xml = resources_dir.join("hesper.gresource.xml");
    let style_css = resources_dir.join("style.css");

    println!("cargo:rerun-if-changed={}", gresource_xml.display());
    println!("cargo:rerun-if-changed={}", style_css.display());
    println!("cargo:rerun-if-changed={}", ui_dir.display());
    println!(
        "cargo:rerun-if-changed={}",
        resources_dir.join("icons").display()
    );

    let blp_files = collect_blp_files(&ui_dir);
    assert!(
        !blp_files.is_empty(),
        "未在 `{}` 找到任何 .blp Blueprint 模板",
        ui_dir.display()
    );
    for blp in &blp_files {
        println!("cargo:rerun-if-changed={}", blp.display());
    }

    let mut cmd = Command::new("blueprint-compiler");
    cmd.arg("batch-compile").arg(&out_dir).arg(&resources_dir);
    for blp in &blp_files {
        cmd.arg(blp);
    }

    let output = cmd.output().unwrap_or_else(|e| {
        panic!("无法启动系统 `blueprint-compiler`（请确认已安装 blueprint-compiler >= 0.16）: {e}")
    });
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "blueprint-compiler batch-compile 失败 (status={}):\nstdout:\n{}\nstderr:\n{}",
            output.status, stdout, stderr
        );
    }

    let expected_ui = Path::new(&out_dir).join("ui/window.ui");
    assert!(
        expected_ui.exists(),
        "blueprint-compiler 未生成预期输出 `{}`",
        expected_ui.display()
    );

    glib_build_tools::compile_resources(
        &[out_dir.as_str(), "resources"],
        "resources/hesper.gresource.xml",
        "hesper.gresource",
    );
}
