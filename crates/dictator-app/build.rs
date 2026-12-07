use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/dictator.rc");
    println!("cargo:rerun-if-changed=assets/dictator.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let assets_dir = manifest_dir.join("assets");
    let rc_path = assets_dir.join("dictator.rc");
    let res_path = out_dir.join("dictator.res");

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };

    let rc_exe = find_rc_exe(arch).unwrap_or_else(|| {
        panic!("Could not locate Windows SDK rc.exe on PATH or under Windows Kits\\10\\bin");
    });

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/c65001")
        .arg("/I")
        .arg(&assets_dir)
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|e| panic!("Failed to spawn {}: {e}", rc_exe.display()));

    if !status.success() {
        panic!(
            "{} failed with exit code {:?} while compiling {}",
            rc_exe.display(),
            status.code(),
            rc_path.display()
        );
    }

    println!("cargo:rustc-link-arg-bins={}", res_path.display());
}

fn find_rc_exe(target_arch: &str) -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let pf86 = env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let kits_bin = pf86.join("Windows Kits").join("10").join("bin");
    let entries = fs::read_dir(&kits_bin).ok()?;

    let mut version_dirs: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with("10.0.") {
            continue;
        }
        let parsed_ver: Vec<u64> = name
            .split('.')
            .filter_map(|part| part.parse::<u64>().ok())
            .collect();
        version_dirs.push((parsed_ver, path));
    }

    version_dirs.sort_by(|a, b| b.0.cmp(&a.0));

    let arch_order: Vec<&str> = match target_arch {
        "arm64" => vec!["arm64", "x64", "x86"],
        "x86" => vec!["x86", "x64"],
        _ => vec!["x64", "arm64", "x86"],
    };

    for (_ver, ver_dir) in version_dirs {
        for arch in &arch_order {
            let candidate = ver_dir.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}
