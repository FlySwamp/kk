#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const SHADER_MODULES: [&str; 9] = [
    "quad",
    "opaque_quad",
    "shadow",
    "path_tile",
    "underline",
    "monochrome_sprite",
    "subpixel_sprite",
    "polychrome_sprite",
    BACKDROP,
];

/// The glass. It is written in WGSL, in its own file.
const BACKDROP: &str = "backdrop";

/// Pairs of (entry point suffix, compiled file suffix).
const SHADER_STAGES: [(&str, &str); 2] = [("vertex", "vs"), ("fragment", "ps")];

fn shader_object_name(module: &str, file_suffix: &str) -> String {
    format!("{module}_{file_suffix}.cso")
}

/// Builds that target Windows embed precompiled HLSL shaders.
///
/// On Windows they are compiled with `fxc.exe`. Other hosts (e.g. cross-compiling
/// with `cargo-xwin`) have no `fxc.exe`, so set `GPUI_SHADERS_DIR` to a directory
/// containing the `.cso` files from gpui_renderer_d3d11's `OUT_DIR` in a Windows build with
/// the same HLSL sources.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/shaders.hlsl");
    println!("cargo:rerun-if-changed=src/glass.wgsl");
    println!("cargo:rerun-if-env-changed=GPUI_FXC_PATH");
    println!("cargo:rerun-if-env-changed=GPUI_SHADERS_DIR");

    let targets_windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if !targets_windows {
        return;
    }
    let debug_assertions = env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    if let Some(shaders_dir) = env::var_os("GPUI_SHADERS_DIR") {
        copy_precompiled_shaders(Path::new(&shaders_dir), &out_dir);
    } else {
        #[cfg(windows)]
        shader_compilation::compile_shaders(&out_dir, debug_assertions);

        #[cfg(not(windows))]
        if debug_assertions {
            write_placeholder_shaders(&out_dir);
        } else {
            panic!(
                "Release builds for Windows compile shaders with fxc.exe, which only runs on Windows. \
                 Set GPUI_SHADERS_DIR to a directory containing the .cso files from gpui_renderer_d3d11's \
                 OUT_DIR in a Windows build."
            );
        }
    }
}

fn copy_precompiled_shaders(shaders_dir: &Path, out_dir: &Path) {
    println!("cargo:rerun-if-changed={}", shaders_dir.display());
    for module in SHADER_MODULES {
        for (_, file_suffix) in SHADER_STAGES {
            let name = shader_object_name(module, file_suffix);
            let source = shaders_dir.join(&name);
            fs::copy(&source, out_dir.join(&name)).unwrap_or_else(|e| {
                panic!(
                    "Failed to copy {} from GPUI_SHADERS_DIR: {e}",
                    source.display()
                )
            });
        }
    }
}

/// Lets debug builds for Windows (e.g. `cargo check`) succeed on hosts without `fxc.exe`.
/// The resulting binary cannot create a D3D11 renderer.
#[cfg(not(windows))]
fn write_placeholder_shaders(out_dir: &Path) {
    for module in SHADER_MODULES {
        for (_, file_suffix) in SHADER_STAGES {
            let path = out_dir.join(shader_object_name(module, file_suffix));
            fs::write(&path, [])
                .unwrap_or_else(|e| panic!("Failed to write {}: {e}", path.display()));
        }
    }
}

#[cfg(windows)]
mod shader_compilation {
    use std::{
        path::{Path, PathBuf},
        process::{self, Command},
    };

    pub fn compile_shaders(out_dir: &Path, debug_assertions: bool) {
        let shader_path =
            PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("src/shaders.hlsl");
        let fxc_path = find_fxc_compiler();
        let glass_path = out_dir.join("glass.hlsl");
        std::fs::write(&glass_path, glass_in_hlsl()).unwrap();

        let optimization_flags: &[&str] = if debug_assertions {
            &["/Od", "/Zi"]
        } else {
            &["/O3"]
        };

        for module in super::SHADER_MODULES {
            for (entry_point_suffix, file_suffix) in super::SHADER_STAGES {
                let entry_point = format!("{module}_{entry_point_suffix}");
                let profile = format!("{file_suffix}_4_1");
                let output_path = out_dir.join(super::shader_object_name(module, file_suffix));
                let output = Command::new(&fxc_path)
                    .args(["/nologo", "/T", &profile, "/E", &entry_point, "/Fo"])
                    .arg(&output_path)
                    .args(optimization_flags)
                    .arg(if module == super::BACKDROP {
                        &glass_path
                    } else {
                        &shader_path
                    })
                    .output();

                match output {
                    Ok(result) if result.status.success() => {}
                    Ok(result) => {
                        println!(
                            "cargo::error=Shader compilation failed for {entry_point}:\n{}",
                            String::from_utf8_lossy(&result.stderr)
                        );
                        process::exit(1);
                    }
                    Err(e) => {
                        println!("cargo::error=Failed to run fxc for {entry_point}: {e}");
                        process::exit(1);
                    }
                }
            }
        }
    }

    /// `glass.wgsl` for the compiler of Windows.
    fn glass_in_hlsl() -> String {
        use naga::back::hlsl::{BindTarget, Options, PipelineOptions, ShaderModel, Writer};
        use naga::valid::{Capabilities, ValidationFlags, Validator};

        let source = std::fs::read_to_string("src/glass.wgsl").unwrap();
        let module = naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|e| panic!("glass.wgsl: {}", e.emit_to_string(&source)));
        let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .unwrap_or_else(|e| panic!("glass.wgsl: {}", e.emit_to_string(&source)));
        let place = |(binding, register)| {
            let target = BindTarget {
                register,
                ..Default::default()
            };
            (naga::ResourceBinding { group: 0, binding }, target)
        };
        let options = Options {
            shader_model: ShaderModel::V5_0,
            fake_missing_bindings: false,
            binding_map: [(0, 2), (1, 3), (2, 0)].into_iter().map(place).collect(),
            ..Default::default()
        };
        let mut hlsl = String::new();
        Writer::new(&mut hlsl, &options, &PipelineOptions::default())
            .write(&module, &info, None)
            .unwrap();

        // The graphics card filters the snapshot itself.
        let start = hlsl.find("float4 sampled(").expect("`sampled` in glass.wgsl");
        let end = start + hlsl[start..].find("\n}").unwrap();
        hlsl.replace_range(
            start..end,
            "SamplerState filtering : register(s0);\n\
             float4 sampled(float2 uv, float lod)\n{\n\
             float2 at = (uv * frame.viewport_size - frame.copy_start) / frame.copy_size;\n\
             return backdrop.SampleLevel(filtering, at, lod);",
        );
        hlsl
    }

    /// You can set the `GPUI_FXC_PATH` environment variable to specify the path to the fxc.exe compiler.
    fn find_fxc_compiler() -> PathBuf {
        if let Ok(path) = std::env::var("GPUI_FXC_PATH")
            && Path::new(&path).exists()
        {
            return PathBuf::from(path);
        }

        let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let sdk = find_msvc_tools::find_windows_sdk(&target_arch)
            .unwrap_or_else(|| panic!("Failed to find the Windows SDK"));
        sdk.path()
            .map(|directory| directory.join("fxc.exe"))
            .find(|path| path.is_file())
            .unwrap_or_else(|| {
                panic!(
                    "Failed to find fxc.exe in Windows SDK {}. Set GPUI_FXC_PATH to its location.",
                    sdk.sdk_version()
                )
            })
    }
}
