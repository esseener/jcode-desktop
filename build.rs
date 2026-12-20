use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn command_output(program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("failed to run {program}: {error}"));
    if !output.status.success() {
        panic!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout)
        .expect("command output was not UTF-8")
        .trim()
        .to_owned()
}

fn main() {
    println!("cargo:rerun-if-changed=packaging/macos/updater_bootstrap.m");
    println!("cargo:rerun-if-changed=packaging/windows/jcode-desktop.rc");
    println!("cargo:rerun-if-changed=packaging/windows/jcode.ico");

    let target = env::var("TARGET").expect("TARGET was not set by Cargo");
    // Windows reserves only 1 MiB for the main thread, which GPUI renders on.
    // Deep element trees (the applet showcase) overflowed it, so match the
    // 8 MiB Linux and macOS give the main thread.
    if target.ends_with("windows-msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    } else if target.ends_with("windows-gnu") || target.ends_with("windows-gnullvm") {
        println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
    }
    if target.contains("windows") {
        compile_windows_resources(&target);
    }
    if !target.ends_with("apple-darwin") {
        return;
    }

    let clang_target = match target.as_str() {
        "aarch64-apple-darwin" => "arm64-apple-macos13.0",
        "x86_64-apple-darwin" => "x86_64-apple-macos13.0",
        other => panic!("unsupported macOS target: {other}"),
    };
    let clang = command_output("xcrun", &["--find", "clang"]);
    let sdk = command_output("xcrun", &["--sdk", "macosx", "--show-sdk-path"]);
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR was not set by Cargo"));
    let object = out.join("updater_bootstrap.o");

    let status = Command::new(clang)
        .args([
            "-fobjc-arc",
            "-fmodules",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-target",
            clang_target,
            "-isysroot",
            &sdk,
            "-c",
            "packaging/macos/updater_bootstrap.m",
            "-o",
        ])
        .arg(&object)
        .status()
        .expect("failed to compile the macOS updater bootstrap");
    assert!(
        status.success(),
        "failed to compile the macOS updater bootstrap"
    );

    // Link the object directly so the Objective-C class and its +load method
    // cannot be discarded as an unreferenced member of a static archive.
    println!(
        "cargo:rustc-link-arg-bin=jcode-desktop={}",
        object.display()
    );
    println!("cargo:rustc-link-lib=framework=AppKit");
}

enum WindowsResourceCompiler {
    // rc.exe and llvm-rc.exe share the same command-line shape.
    RcLike(PathBuf),
    Windres(PathBuf),
}

impl WindowsResourceCompiler {
    fn program(&self) -> &Path {
        match self {
            Self::RcLike(program) | Self::Windres(program) => program,
        }
    }
}

fn compile_windows_resources(target: &str) {
    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR was not set by Cargo"),
    );
    let windows_dir = manifest_dir.join("packaging").join("windows");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR was not set by Cargo"));
    let out_res = out_dir.join("jcode-desktop.res");

    let compiler = select_windows_resource_compiler(target);
    // Run inside packaging/windows and use relative source paths so resource
    // compilers (windres in particular) never choke on spaces in the checkout
    // path. The output path stays absolute because OUT_DIR is outside the repo.
    let mut command = match &compiler {
        WindowsResourceCompiler::RcLike(program) => {
            let mut command = Command::new(program);
            command
                .args(["/nologo", "/fo"])
                .arg(&out_res)
                .args(["/I", ".", "jcode-desktop.rc"]);
            command
        }
        WindowsResourceCompiler::Windres(program) => {
            let mut command = Command::new(program);
            command
                .args(["--include-dir", ".", "-O", "res", "jcode-desktop.rc", "-o"])
                .arg(&out_res);
            command
        }
    };
    let output = command
        .current_dir(&windows_dir)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "failed to run Windows resource compiler {}: {error}",
                compiler.program().display()
            )
        });
    if !output.status.success() {
        panic!(
            "failed to compile Windows resources with {}: {}\nstdout:\n{}\nstderr:\n{}",
            compiler.program().display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let metadata = std::fs::metadata(&out_res).unwrap_or_else(|error| {
        panic!(
            "Windows resource compiler {} succeeded but produced no resource file at {}: {error}",
            compiler.program().display(),
            out_res.display()
        )
    });
    if metadata.len() == 0 {
        panic!(
            "Windows resource compiler {} produced an empty resource file at {}",
            compiler.program().display(),
            out_res.display()
        );
    }

    // Embed the RT_GROUP_ICON resource (integer ID 1) into the executable so
    // gpui_windows, shortcuts, and the uninstall entry all resolve the app icon.
    println!("cargo:rustc-link-arg-bin=jcode-desktop={}", out_res.display());
}

fn select_windows_resource_compiler(target: &str) -> WindowsResourceCompiler {
    if target.ends_with("windows-msvc") {
        if let Some(rc) = env::var_os("RC").filter(|value| !value.is_empty()) {
            return WindowsResourceCompiler::RcLike(PathBuf::from(rc));
        }
        if let Some(rc) = find_program_in_path("rc.exe") {
            return WindowsResourceCompiler::RcLike(rc);
        }
        if let Some(rc) = find_latest_windows_kits_rc() {
            return WindowsResourceCompiler::RcLike(rc);
        }
        if let Some(rc) = find_program_in_path("llvm-rc.exe") {
            return WindowsResourceCompiler::RcLike(rc);
        }
    } else {
        if let Some(rc) = find_program_in_path("llvm-rc.exe") {
            return WindowsResourceCompiler::RcLike(rc);
        }
        if let Some(windres) = find_program_in_path("windres.exe") {
            return WindowsResourceCompiler::Windres(windres);
        }
    }
    panic!(
        "failed to locate a Windows resource compiler for target {target}: \
         install the Windows SDK (rc.exe) or LLVM (llvm-rc.exe)"
    );
}

fn find_program_in_path(program: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

fn find_latest_windows_kits_rc() -> Option<PathBuf> {
    const KITS_BIN_DIRS: [&str; 2] = [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ];
    let mut candidates: Vec<([u64; 4], PathBuf)> = Vec::new();
    for root in KITS_BIN_DIRS {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let rc = entry.path().join("x64").join("rc.exe");
            if !rc.is_file() {
                continue;
            }
            let name = entry.file_name();
            candidates.push((version_key(&name.to_string_lossy()), rc));
        }
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    candidates.into_iter().next().map(|(_, rc)| rc)
}

fn version_key(version: &str) -> [u64; 4] {
    let mut key = [0; 4];
    for (slot, part) in key.iter_mut().zip(version.split('.')) {
        *slot = part.parse().unwrap_or(0);
    }
    key
}
