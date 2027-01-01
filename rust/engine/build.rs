fn main() {
    println!("cargo:rerun-if-changed=shim/subset.c");
    #[cfg(feature = "mupdf")]
    cc::Build::new().file("shim/subset.c").compile("babeldoc_engine_subset");
}
