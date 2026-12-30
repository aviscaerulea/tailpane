//! マニフェストとバージョン情報の埋め込み。

fn main() {
    println!("cargo:rerun-if-changed=tailpane.manifest");
    winresource::WindowsResource::new()
        .set_manifest_file("tailpane.manifest")
        .set("FileDescription", "tailpane")
        .compile()
        .expect("マニフェストを埋め込めない");
}
