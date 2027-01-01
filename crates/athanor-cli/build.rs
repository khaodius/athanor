//! Embeds the icon and version information in the Windows executable.

fn main() {
    println!("cargo::rerun-if-changed=../../assets/icons/athanor.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../../assets/icons/athanor.ico");
    res.set("ProductName", "Athanor");
    res.set("FileDescription", "Athanor command line");
    res.set("CompanyName", "khaodius");
    res.set("LegalCopyright", "Licensed under the MIT License");
    if let Err(e) = res.compile() {
        println!("cargo::warning=could not embed the Windows icon: {e}");
    }
}
