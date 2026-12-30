fn main() {
    println!("cargo:rerun-if-changed=assets/oxidock.rc");
    println!("cargo:rerun-if-changed=assets/oxidock.ico");

    let version = concat!(
        "APP_VERSION=",
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0",
    );
    let version_string = concat!("APP_VERSION_STRING=\"", env!("CARGO_PKG_VERSION"), "\"");
    embed_resource::compile("assets/oxidock.rc", [version, version_string])
        .manifest_required()
        .expect("could not embed oxidock's Windows resources");
}
