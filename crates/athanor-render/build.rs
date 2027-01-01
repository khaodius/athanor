//! Links NVIDIA's DLSS library when it is there: `scripts/fetch-dlss.ps1` puts it in
//! `vendor/dlss`, and `DLSS_SDK` names another copy. Its licence keeps it out of the
//! repository; without it everything builds, and DLSS says why it is off.

use std::path::{Path, PathBuf};

const LIB: &str = "nvsdk_ngx_s";
const DLLS: [&str; 3] = ["nvngx_dlss.dll", "nvngx_dlssd.dll", "nvngx_dlssg.dll"];

fn main() {
    println!("cargo::rustc-check-cfg=cfg(ngx)");
    println!("cargo::rerun-if-env-changed=DLSS_SDK");
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let vendored = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/dlss");
    println!("cargo::rerun-if-changed={}", vendored.display());
    let sdk = var("DLSS_SDK").unwrap_or(vendored);
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // Flat, as the script leaves it, or laid out as NVIDIA's repository.
    let find = |file: &str, sub: &str| {
        [sdk.join(file), sdk.join("lib/Windows_x86_64").join(sub).join(file)]
            .into_iter()
            .find(|p| p.is_file())
    };
    let Some(lib) = find(&format!("{LIB}.lib"), "x64") else { return };
    println!("cargo::rerun-if-changed={}", lib.display());
    println!("cargo::rustc-cfg=ngx");
    println!("cargo::rustc-link-search=native={}", lib.parent().unwrap().display());
    println!("cargo::rustc-link-lib=static:-bundle={LIB}");
    for l in ["advapi32", "user32", "shell32", "version"] {
        println!("cargo::rustc-link-lib={l}");
    }
    // Beside the program, where the library looks first.
    let Some(out) = var("OUT_DIR") else { return };
    let Some(profile) = out.ancestors().skip_while(|p| !p.ends_with("build")).nth(1) else {
        return;
    };
    for dll in DLLS {
        let Some(from) = find(dll, "rel") else {
            println!("cargo::warning={dll} is not in {}", sdk.display());
            continue;
        };
        println!("cargo::rerun-if-changed={}", from.display());
        let to = profile.join(dll);
        let len = |p: &Path| p.metadata().map(|m| m.len()).ok();
        if len(&from) != len(&to)
            && let Err(e) = std::fs::copy(&from, &to)
        {
            println!("cargo::warning={dll} was not copied beside the program: {e}");
        }
    }
}
