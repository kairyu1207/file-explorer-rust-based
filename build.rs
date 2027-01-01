// Exe icon shown in Explorer and on the taskbar. assets/make-icons.ps1 generates the .res.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins={dir}\\assets\\explorer.res");
    println!("cargo:rerun-if-changed=assets/explorer.res");
}
