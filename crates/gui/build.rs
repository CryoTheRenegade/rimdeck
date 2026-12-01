//! Embeds icon.ico (rendered from assets/icon.svg) so Explorer, shortcuts and the taskbar show the logo.

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("icon.ico");
    // A missing resource compiler should cost the icon, not the install.
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed the exe icon: {e}");
    }
}
