fn main() {
    println!("cargo:rerun-if-changed=assets/bunnery.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/bunnery.ico");
    res.compile().expect("could not embed the Bunnery icon");
}
