//! Links in the version info and manifest (res/awm.rc, res/awm.manifest) and AWM's logo
//! (res/awm.svg, as res/awm.ico, plus the grey res/awm-off.ico for "AWM is
//! off") so the exe shows it in Explorer, Search and
//! the Start menu. res/awm-icon.o is that icon already compiled as a resource (by windres:
//! `windres -O coff -i res/awm.rc -o res/awm-icon.o`), so building needs no resource compiler.
//! The .ico files are made from the SVG by res/svgico.cs. The tray and Settings load them too.
fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=res/awm-icon.o");
    // the version in it has to be this one: after changing it, run windres again
    let version: Vec<u8> = std::env::var("CARGO_PKG_VERSION").unwrap().encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let res = std::fs::read("res/awm-icon.o").unwrap();
    assert!(res.windows(version.len()).any(|w| w == version), "res/awm-icon.o has another version than Cargo.toml: set it in res/awm.rc and res/awm.manifest, then run windres (see build.rs)");
    println!("cargo:rustc-link-arg-bins={dir}/res/awm-icon.o");
    // MinGW gcc would add its own default manifest beside ours; this empty stand-in replaces it
    println!("cargo:rustc-link-arg-bins=-B{dir}/res/nomanifest/");
}
