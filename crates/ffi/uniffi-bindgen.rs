//! UniFFI's code generator, run by `apps/macos/scripts/build-rust.sh` to write the Swift
//! bindings from the built library.

fn main() {
    uniffi::uniffi_bindgen_main();
}
