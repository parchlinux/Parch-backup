use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=data/com.parchlinux.backup.gresource.xml");
    println!("cargo:rerun-if-changed=data/style.css");
    println!("cargo:rerun-if-changed=data/ui");

    if env::var_os("CARGO_FEATURE_GUI").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ui_src_dir = manifest_dir.join("data/ui");
    let ui_out_dir = out_dir.join("ui");

    fs::create_dir_all(&ui_out_dir).expect("failed to create OUT_DIR/ui");

    let mut blp_files: Vec<PathBuf> = fs::read_dir(&ui_src_dir)
        .expect("failed to read data/ui")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension().and_then(|e| e.to_str()) == Some("blp")).then_some(path)
        })
        .collect();
    blp_files.sort();
    assert!(!blp_files.is_empty(), "no .blp files found in data/ui");

    let status = Command::new("blueprint-compiler")
        .arg("batch-compile")
        .arg(&ui_out_dir)
        .arg(&ui_src_dir)
        .args(&blp_files)
        .status()
        .expect("failed to run blueprint-compiler (install blueprint-compiler to build the GUI)");
    assert!(status.success(), "blueprint-compiler failed with {status}");

    let gresource_xml = manifest_dir.join("data/com.parchlinux.backup.gresource.xml");
    let gresource_out = out_dir.join("parch-backup.gresource");
    let status = Command::new("glib-compile-resources")
        .arg("--target")
        .arg(&gresource_out)
        .arg(format!("--sourcedir={}", out_dir.display()))
        .arg(format!("--sourcedir={}", manifest_dir.join("data").display()))
        .arg(&gresource_xml)
        .status()
        .expect("failed to run glib-compile-resources (install glib2 to build the GUI)");
    assert!(
        status.success(),
        "glib-compile-resources failed with {status}"
    );
}
