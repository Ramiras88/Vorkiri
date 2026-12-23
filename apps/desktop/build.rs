//! Windows build steps:
//! - Embed the app icon and version info, so Explorer, the taskbar and
//!   Alt+Tab show the Vorkiri mark.
//! - Delay-load Media Foundation: Windows "N" editions ship without it, and
//!   `sivryn_media::media_foundation_available` guards every call into it.

fn main() {
    let build = 28u16;
    let version = format!("{}.{}", env!("CARGO_PKG_VERSION"), build);
    println!("cargo:rustc-env=VORKIRI_BUILD={build}");
    println!("cargo:rustc-env=VORKIRI_VERSION={version}");
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target != "windows" {
        return;
    }
    println!("cargo:rerun-if-changed=assets/icons/sivryn.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icons/sivryn.ico");
        res.set("ProductName", "Vorkiri");
        res.set("FileDescription", "Vorkiri");
        let numeric =
            version.split('.').fold(0u64, |acc, v| (acc << 16) | u64::from(v.parse::<u16>().expect("version")));
        res.set("CompanyName", "Vorkiri").set("InternalName", "Vorkiri").set("OriginalFilename", "Vorkiri.exe");
        res.set("FileVersion", &version).set("ProductVersion", &version);
        res.set_version_info(winresource::VersionInfo::FILEVERSION, numeric);
        res.set_version_info(winresource::VersionInfo::PRODUCTVERSION, numeric);
        res.compile().expect("Vorkiri Windows resource");
    }
    if env == "msvc" {
        for dll in ["mfplat.dll", "mfreadwrite.dll", "mf.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
}
