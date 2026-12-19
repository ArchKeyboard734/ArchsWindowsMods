//! Links in AWM's icon (the red star with A and M, res/awm.ico) so the exe shows it in Explorer, Search and
//! the Start menu. res/awm-icon.o is that icon already compiled as a resource (by windres:
//! `windres -O coff -i res/awm.rc -o res/awm-icon.o`), so building needs no resource compiler.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=res/awm-icon.o");
    println!("cargo:rustc-link-arg-bins={dir}/res/awm-icon.o");
}
