// 탐색기와 작업 표시줄에 보이는 exe 아이콘. .res는 assets/make-icons.ps1이 만든다.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg-bins={dir}\\assets\\explorer.res");
    println!("cargo:rerun-if-changed=assets/explorer.res");
}
