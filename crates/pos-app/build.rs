use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile Slint UI");
    windows_exe_icon();
}

/// The picture Windows shows for MerchantPOS.exe itself (Explorer, desktop shortcut, taskbar pin).
/// The windows draw their own icon from the same file (`icon:` in the .slint files); this is the
/// one for the file. It is a resource linked into the exe, so it is only done for Windows
/// builds. Cross-building from Linux needs `x86_64-w64-mingw32-windres`, which comes with
/// mingw-w64-gcc; if it is missing the build still succeeds, just with the plain exe icon.
fn windows_exe_icon() {
    let ico = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../assets/icon.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("gnu") {
        println!("cargo:warning=the exe icon is only added for the MinGW (gnu) Windows build");
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc = out.join("icon.rc");
    let obj = out.join("icon.o");
    // windres wants forward slashes, also for a path on a Windows PC
    let ico_path = ico.canonicalize().unwrap_or(ico).display().to_string().replace('\\', "/");
    let ico_path = ico_path.trim_start_matches("//?/");
    if fs::write(&rc, format!("1 ICON \"{ico_path}\"\n")).is_err() {
        println!("cargo:warning=could not write the icon resource; the exe keeps the plain icon");
        return;
    }
    let windres = if cfg!(windows) { "windres" } else { "x86_64-w64-mingw32-windres" };
    match Command::new(windres).args(["-O", "coff", "-i"]).arg(&rc).arg("-o").arg(&obj).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bins={}", obj.display()),
        _ => println!("cargo:warning={windres} failed or is missing, so MerchantPOS.exe keeps the plain icon (sudo pacman -S --needed mingw-w64-gcc)"),
    }
}
