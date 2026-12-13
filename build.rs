// Export the executable's std::thread::hardware_concurrency() so that librlottie resolves to
// it and sizes its rasterizer pool from the render thread (src/ui/components/lottie_animation.rs).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg=-Wl,--export-dynamic-symbol=_ZNSt6thread20hardware_concurrencyEv");
}
