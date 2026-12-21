//! Locate the matching Electron executable, JS bindings and native library together.
//! Only use explicit absolute paths or conventional installation directories.
use std::path::{Path, PathBuf};

type Engine = (PathBuf, PathBuf, PathBuf);

fn in_bundle(exe: &Path, resources: &Path, package: &str, library: &str) -> Option<Engine> {
    if !exe.is_absolute() || !exe.is_file() {
        return None;
    }
    for bundle in ["server.asar", "app.asar"] {
        let archive = resources.join(bundle);
        let native = resources
            .join(format!("{bundle}.unpacked/node_modules/@transcribe-cpp"))
            .join(package)
            .join(library);
        if archive.is_file() && native.is_file() {
            return Some((
                exe.into(),
                archive.join("node_modules/transcribe-cpp/dist/index.js"),
                native,
            ));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn locate(exe: &Path) -> Option<Engine> {
    let exe = exe.canonicalize().ok()?;
    let package = match std::env::consts::ARCH {
        "x86_64" => "linux-x64-cpu-vulkan",
        "aarch64" => "linux-arm64-cpu-vulkan",
        _ => return None,
    };
    in_bundle(
        &exe,
        &exe.parent()?.join("resources"),
        package,
        "libtranscribe.so",
    )
}

#[cfg(target_os = "macos")]
fn locate(exe: &Path) -> Option<Engine> {
    let package = match std::env::consts::ARCH {
        "x86_64" => "darwin-x64-cpu",
        "aarch64" => "darwin-arm64-metal",
        _ => return None,
    };
    in_bundle(
        exe,
        &exe.parent()?.parent()?.join("Resources"),
        package,
        "libtranscribe.dylib",
    )
}

pub(super) fn engine_paths() -> Result<Engine, String> {
    if let Some(path) = std::env::var_os("PULSE_T3_EXECUTABLE") {
        let exe = PathBuf::from(path);
        if exe.is_absolute() {
            if let Some(engine) = locate(&exe) {
                return Ok(engine);
            }
        }
        return Err("PULSE_T3_EXECUTABLE must point to an installed or extracted T3 Code executable with speech support.".into());
    }
    #[cfg(target_os = "linux")]
    for exe in [
        "/usr/bin/t3code",
        "/usr/bin/t3code-nightly",
        "/opt/T3 Code/t3code",
        "/opt/t3code/t3code",
        "/opt/T3 Code (Nightly)/t3code-nightly",
        "/usr/lib/t3code/t3code",
    ] {
        if let Some(engine) = locate(Path::new(exe)) {
            return Ok(engine);
        }
    }
    #[cfg(target_os = "macos")]
    for dir in std::iter::once(PathBuf::from("/Applications"))
        .chain(directories::BaseDirs::new().map(|b| b.home_dir().join("Applications")))
    {
        for name in ["T3 Code", "T3 Code (Nightly)", "T3 Code (Beta)"] {
            for bin in [name, "t3code", "t3code-nightly"] {
                if let Some(engine) = locate(&dir.join(format!("{name}.app/Contents/MacOS/{bin}")))
                {
                    return Ok(engine);
                }
            }
        }
    }
    Err("Install T3 Code Desktop with speech support, set PULSE_T3_EXECUTABLE, or choose Local endpoint.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn speech_library_must_match_archive_and_platform() {
        let root = std::env::temp_dir().join(format!("pulse-runtime-{}", uuid::Uuid::new_v4()));
        let native = root.join(
            "app.asar.unpacked/node_modules/@transcribe-cpp/linux-x64-cpu-vulkan/libtranscribe.so",
        );
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        let executable = root.join("t3code");
        for file in [&executable, &native, &root.join("server.asar")] {
            std::fs::write(file, []).unwrap();
        }
        let find = |platform| in_bundle(&executable, &root, platform, "libtranscribe.so");
        assert!(find("linux-x64-cpu-vulkan").is_none());
        std::fs::write(root.join("app.asar"), []).unwrap();
        assert!(find("linux-arm64-cpu-vulkan").is_none());
        assert_eq!(find("linux-x64-cpu-vulkan").unwrap().2, native);
        std::fs::remove_dir_all(root).unwrap();
    }
}
