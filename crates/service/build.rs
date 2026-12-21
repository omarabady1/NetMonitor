use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
    );
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("expected crates/service inside workspace");
    let windivert_dir = workspace_root.join("third_party").join("windivert");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let target_dir = out_dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|name| name == "build"))
        .and_then(|p| p.parent())
        .expect("expected OUT_DIR inside a target/<profile>/build directory");

    for file in ["WinDivert.dll", "WinDivert64.sys"] {
        let src = windivert_dir.join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let dst = target_dir.join(file);
        let unchanged = matches!(
            (fs::read(&src), fs::read(&dst)),
            (Ok(a), Ok(b)) if a == b
        );
        if !unchanged {
            fs::copy(&src, &dst).unwrap_or_else(|err| {
                panic!(
                    "failed to copy {} to {}: {err}",
                    src.display(),
                    dst.display()
                )
            });
        }
    }
}
