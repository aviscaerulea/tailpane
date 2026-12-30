//! マニフェスト、アイコン、バージョン情報の埋め込み。

fn main() {
    println!("cargo:rerun-if-changed=tailpane.manifest");
    println!("cargo:rerun-if-changed=assets/tailpane.ico");
    winresource::WindowsResource::new()
        .set_manifest_file("tailpane.manifest")
        .set_icon_with_id("assets/tailpane.ico", "1")
        .set("FileDescription", "tailpane")
        .compile()
        .expect("リソースを埋め込めない");
}
