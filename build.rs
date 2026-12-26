fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");
    let version = [
        concat!("KELVIN_MAJOR=", env!("CARGO_PKG_VERSION_MAJOR")),
        concat!("KELVIN_MINOR=", env!("CARGO_PKG_VERSION_MINOR")),
        concat!("KELVIN_PATCH=", env!("CARGO_PKG_VERSION_PATCH")),
        concat!("KELVIN_VERSION=\"", env!("CARGO_PKG_VERSION"), "\""),
    ];
    embed_resource::compile_for("res/app.rc", ["Kelvin"], version)
        .manifest_required()
        .unwrap();
}
