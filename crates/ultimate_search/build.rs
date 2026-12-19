fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("ProductName", "UltimateSearch");
    res.set("FileDescription", "UltimateSearch");
    res.set("OriginalFilename", "UltimateSearch.exe");
    res.compile()
        .expect("failed to compile Windows resources (is the Windows SDK installed?)");
}
