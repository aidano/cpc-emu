fn main() {
    // Build scripts are compiled with the package's feature set, so this
    // gate keeps the .slint compile (and the slint-build dependency) out of
    // core-only builds like the iOS static library.
    #[cfg(feature = "gui")]
    slint_build::compile("ui/cpc.slint").unwrap();
}
