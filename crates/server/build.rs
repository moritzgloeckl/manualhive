// Rebuild the server crate when the embedded web UI changes (or appears).
fn main() {
    println!("cargo:rerun-if-changed=../../web/build");
}
