// 탐색기와 작업 표시줄에 보이는 exe 아이콘. .res는 assets/make-icons.ps1이 만든다.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    for name in ["explorer", "taskmgr"] {
        println!("cargo:rustc-link-arg-bin={name}={dir}\\assets\\{name}.res");
        println!("cargo:rerun-if-changed=assets/{name}.res");
    }
}
