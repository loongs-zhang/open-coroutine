use cargo_metadata::MetadataCommand;
use std::env::var;
use std::fs::{copy, read_dir};
use std::path::PathBuf;
use tracing::{Level, info};
use tracing_appender::rolling::{RollingFileAppender, Rotation};

fn main() {
    // init log
    let out_dir = PathBuf::from(var("OUT_DIR").expect("OUT_DIR not found"));
    let target_dir = out_dir
        .parent()
        .expect("can not find deps dir")
        .parent()
        .expect("can not find deps dir")
        .parent()
        .expect("can not find deps dir")
        .parent()
        .expect("can not find deps dir");
    _ = tracing_subscriber::fmt()
        .with_writer(RollingFileAppender::new(
            Rotation::NEVER,
            target_dir,
            "open-coroutine-build.log",
        ))
        .with_thread_names(true)
        .with_line_number(true)
        .with_max_level(Level::INFO)
        .with_timer(tracing_subscriber::fmt::time::OffsetTime::new(
            time::UtcOffset::from_hms(8, 0, 0).expect("create UtcOffset failed !"),
            time::format_description::well_known::Rfc2822,
        ))
        .try_init();
    // build dylib
    let target = var("TARGET").expect("env not found");
    let mut cargo = std::process::Command::new("cargo");
    let mut cmd = cargo.arg("build").arg("--target").arg(target.clone());
    if cfg!(not(debug_assertions)) {
        cmd = cmd.arg("--release");
    }
    let mut hook_toml = PathBuf::from(var("CARGO_MANIFEST_DIR").expect("env not found"))
        .parent()
        .expect("parent not found")
        .join("hook")
        .join("Cargo.toml");
    // The hook cdylib statically links open-coroutine-core, so changes under
    // ../hook or ../core must retrigger this script or the copied DLL goes
    // stale. In the packaged layout these siblings do not exist; the registry
    // sources are covered by cargo's own fingerprinting.
    let workspace_root = PathBuf::from(var("CARGO_MANIFEST_DIR").expect("env not found"))
        .parent()
        .expect("parent not found")
        .to_path_buf();
    for dir in ["hook/src", "core/src"] {
        let path = workspace_root.join(dir);
        if path.is_dir() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    let metadata = MetadataCommand::default()
        .no_deps()
        .exec()
        .expect("read cargo metadata failed");
    let package = if hook_toml.exists() {
        metadata
            .packages
            .iter()
            .find(|pkg| pkg.name.as_str().eq("open-coroutine"))
            .expect("read current package failed")
    } else {
        metadata
            .packages
            .first()
            .expect("read current package failed")
    };
    info!("read package:{:#?}", package);
    let dependency = package
        .dependencies
        .iter()
        .find(|dep| dep.name.eq("open-coroutine-hook"))
        .expect("open-coroutine-hook not found");
    if !hook_toml.exists() {
        info!(
            "{:?} not exists, find open-coroutine-hook's Cargo.toml in $CARGO_HOME",
            hook_toml
        );
        // 使用cargo_metadata读到依赖版本，结合CARGO_HOME获取open-coroutine-hook的toml
        let dep_src_dir = PathBuf::from(var("CARGO_HOME").expect("CARGO_HOME not found"))
            .join("registry")
            .join("src");
        let crates_parent_dirs = Vec::from_iter(
            read_dir(dep_src_dir.clone())
                .expect("Failed to read deps")
                .flatten(),
        );
        let crates_parent = if crates_parent_dirs.len() == 1 {
            crates_parent_dirs.first().expect("host dir not found")
        } else if let Ok(rustup_dist_server) = var("RUSTUP_DIST_SERVER") {
            let host = rustup_dist_server
                .split("://")
                .last()
                .expect("host not found");
            crates_parent_dirs
                .iter()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .to_string()
                        .contains(host)
                })
                .unwrap_or_else(|| {
                    crates_parent_dirs
                        .iter()
                        .find(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .to_string()
                                .contains("crates.io")
                        })
                        .expect("host dir not found")
                })
        } else {
            crates_parent_dirs
                .iter()
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .to_string()
                        .contains("crates.io")
                })
                .expect("host dir not found")
        }
        .file_name()
        .to_string_lossy()
        .to_string();
        info!("crates parent dirs:{:?}", crates_parent_dirs);
        let version = &dependency
            .req
            .comparators
            .first()
            .expect("version not found");
        hook_toml = dep_src_dir
            .join(crates_parent)
            .join(format!(
                "open-coroutine-hook-{}.{}.{}",
                version.major,
                version.minor.unwrap_or(0),
                version.patch.unwrap_or(0)
            ))
            .join("Cargo.toml");
    }
    info!("open-coroutine-hook's Cargo.toml is here:{:?}", hook_toml);
    if !dependency.uses_default_features {
        cmd = cmd.arg("--no-default-features");
    }
    let mut features = Vec::new();
    if cfg!(feature = "log") {
        features.push("log");
    }
    if cfg!(feature = "preemptive") {
        features.push("preemptive");
    }
    if cfg!(feature = "io") {
        features.push("io");
    }
    if cfg!(feature = "completion_io") {
        features.push("completion_io");
    }
    if cfg!(feature = "syscall") {
        features.push("syscall");
    }
    info!(
        "use open-coroutine-hook's default-features:{} and features:{:?}",
        dependency.uses_default_features, features
    );
    // The main target profile dir is the parent of the `build` dir that
    // contains this build script's OUT_DIR, in both old and new layouts.
    let profile_dir = out_dir
        .ancestors()
        .find(|p| p.file_name() == Some(std::ffi::OsStr::new("build")))
        .and_then(|p| p.parent())
        .expect("can not find profile dir")
        .to_path_buf();
    // `deps` holds executables in the old layout; the profile root holds
    // uplifted executables in the new layout. Copy into both.
    let deps = profile_dir.join("deps");
    // The build script runs on the host, so platform selection must key off
    // the link `TARGET` triple, not `cfg!` (a macOS host cross-building for
    // Windows would otherwise stage the wrong artifact names).
    let link_windows = target.contains("windows");
    let link_linux = target.contains("linux") && !target.contains("darwin");
    let link_macos = target.contains("darwin");
    // The staged dylib in `deps` is shared by every feature-set build of this
    // package: another configuration can overwrite it after this unit's build
    // script last ran, and cargo would not know to rerun. Watching it makes
    // any foreign overwrite dirty this unit so the correct artifact is
    // staged again. Our own restamped copy lands before this unit's
    // fingerprint is written, so it does not self-dirty.
    let staged_dylib = if link_windows {
        Some("open_coroutine_hook.dll")
    } else if link_linux {
        Some("libopen_coroutine_hook.so")
    } else if link_macos {
        Some("libopen_coroutine_hook.dylib")
    } else {
        None
    };
    if let Some(name) = staged_dylib {
        println!("cargo:rerun-if-changed={}", deps.join(name).display());
    }
    let output = cmd
        .arg("--message-format=json")
        .arg("--features")
        .arg(features.join(","))
        .arg("--manifest-path")
        .arg(hook_toml)
        .arg("--target-dir")
        .arg(out_dir.clone())
        .output()
        .expect("failed to build dylib");
    if !output.status.success() {
        panic!("failed to build dylib, status: {}", output.status);
    }
    // The nested target dir accumulates per-unit artifacts from every
    // feature-set build ever run into it, so globbing
    // `build/open-coroutine-hook/*/out` can copy a stale DLL left behind by a
    // previous configuration. `--message-format=json` reports the exact
    // artifacts of this build instead.
    let mut artifacts = Vec::new();
    for line in output.stdout.split(|&b| b == b'\n') {
        let Ok(message) = serde_json::from_slice::<serde_json::Value>(line) else {
            continue;
        };
        if message["reason"] != "compiler-artifact" {
            continue;
        }
        let artifact_target = &message["target"];
        let is_cdylib = artifact_target["crate_types"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|kind| kind == "cdylib"));
        if artifact_target["name"] != "open_coroutine_hook" || !is_cdylib {
            continue;
        }
        artifacts.extend(
            message["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str().map(PathBuf::from)),
        );
    }
    // `deps` holds executables in the old layout; the profile root holds
    // uplifted executables in the new layout. Copy into both.
    let dest_dirs = [profile_dir, deps];
    for dest in &dest_dirs {
        std::fs::create_dir_all(dest).expect("can not create deps dir");
    }
    let mut found = false;
    for from in &artifacts {
        let Some(file_name) = from.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let canonical = if link_linux && file_name.ends_with(".so") {
            "libopen_coroutine_hook.so"
        } else if link_macos && file_name.ends_with(".dylib") {
            "libopen_coroutine_hook.dylib"
        } else if link_windows && file_name.ends_with(".dll") {
            "open_coroutine_hook.dll"
        } else if link_windows && file_name.ends_with(".lib") {
            // covers `open_coroutine_hook.dll.lib` and `open_coroutine_hook.lib`
            "open_coroutine_hook.lib"
        } else {
            continue;
        };
        found = true;
        for dest in &dest_dirs {
            let to = dest.join(canonical);
            copy(from.clone(), to.clone())
                .unwrap_or_else(|e| panic!("copy {from:?} to {to:?} failed: {e}"));
            // `fs::copy` preserves the source mtime, but cargo's
            // `rerun-if-changed` dirty check compares the staged file's
            // mtime against this unit's fingerprint. A foreign feature-set
            // build overwriting the shared `deps` copy would otherwise stage
            // a DLL whose mtime predates this fingerprint and go unnoticed.
            // Restamp to copy time so the overwrite always reads as newer.
            std::fs::OpenOptions::new()
                .write(true)
                .open(&to)
                .and_then(|f| f.set_modified(std::time::SystemTime::now()))
                .unwrap_or_else(|e| panic!("restamp {to:?} failed: {e}"));
            info!("copy {from:?} to {to:?} success!");
        }
    }
    if !found {
        panic!("open_coroutine_hook artifact not found in {artifacts:?}");
    }
    // link dylib
    for dest in &dest_dirs {
        println!("cargo:rustc-link-search=native={}", dest.display());
    }
    println!("cargo:rustc-link-lib=dylib=open_coroutine_hook");
}
