fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest_dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("../../assets/icon.ico");
    let ico_canonical = std::fs::canonicalize(&ico_path).unwrap_or(ico_path);
    let rc_path = out_dir.join("vibecord_icon.rc");
    let res_path = out_dir.join("vibecord_icon.res");
    let escaped = ico_canonical.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(&rc_path, format!("1 ICON \"{escaped}\"\n"))
        .expect("write vibecord_icon.rc");
    let status = std::process::Command::new("llvm-rc")
        .arg("/FO")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("failed to execute llvm-rc");
    assert!(status.success(), "llvm-rc failed with status {status}");
    println!("cargo:rustc-link-arg-bin=vibecord={}", res_path.display());
}
