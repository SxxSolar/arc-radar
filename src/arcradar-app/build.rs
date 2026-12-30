use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(p) = env::var("ARCRC") {
        let path = PathBuf::from(p);
        if path.is_file() {
            return Some(path);
        }
    }
    // Locate x64 Windows SDK rc.exe via vswhere or standard Windows Kits paths.
    let vswhere = Path::new(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe");
    if vswhere.is_file() {
        if let Ok(out) = Command::new(vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.Windows10SDK",
                "-property",
                "installationPath",
            ])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                let candidate = Path::new(&s).join("Windows Kits").join("10");
                if let Some(found) = rc_under_kits(&candidate) {
                    return Some(found);
                }
            }
        }
    }
    let kits_root = env::var("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)"))
        .join("Windows Kits")
        .join("10");
    rc_under_kits(&kits_root).or_else(|| find_in_kits_bin(&kits_root))
}

fn rc_under_kits(kits: &Path) -> Option<PathBuf> {
    // Common versioned SDK directory first (stable if present)
    for ver in ["10.0.26100.0", "10.0.22621.0", "10.0.22000.0", "10.0.19041.0"] {
        let p = kits.join("bin").join(ver).join("x64").join("rc.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    find_in_kits_bin(kits)
}

fn find_in_kits_bin(kits: &Path) -> Option<PathBuf> {
    let bin = kits.join("bin");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter().rev().map(|d| d.join("x64").join("rc.exe")).find(|p| p.is_file())
}

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let rc_file = Path::new(&manifest_dir).join("app.rc");
    let out_res = Path::new(&out_dir).join("app.res");

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; building without embedded .ico/version resource");
        return;
    };

    let rc_result = Command::new(&rc_exe)
        .current_dir(&manifest_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&out_res)
        .arg(&rc_file)
        .output();

    match rc_result {
        Ok(out) if out.status.success() => {
            // Scope the resource object to the binary targets so tests/other bins stay clean.
            println!("cargo:rustc-link-arg-bins={}", out_res.display());
        }
        Ok(out) => {
            println!(
                "cargo:warning=rc.exe failed ({}): {}{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Err(e) => {
            println!("cargo:warning=failed to spawn rc.exe: {e}");
        }
    }
}
