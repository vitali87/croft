#[path = "src/ext_manifest/build_manifests.rs"]
mod build_manifests;

fn main() {
    let root = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    build_manifests::generate_bundled_manifests(
        std::path::Path::new(&root),
        std::path::Path::new(&out_dir),
    );
}
