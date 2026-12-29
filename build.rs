use std::{
    env,
    ffi::OsStr,
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Command,
};

const APP_ICON_ID: &str = "101";
const TEAL_ICON_ID: &str = "102";
const CYBERPUNK_ICON_ID: &str = "103";
const ZELDA_ICON_ID: &str = "104";

fn sdk_tool(name: &str) -> PathBuf {
    let kit = PathBuf::from(env::var_os("ProgramFiles(x86)").unwrap()).join("Windows Kits").join("10").join("bin");
    let mut compilers: Vec<_> = std::fs::read_dir(kit)
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join("x64").join(name))
        .filter(|path| path.is_file())
        .collect();
    compilers.sort();
    compilers.pop().unwrap_or_else(|| panic!("Windows SDK {name} is required"))
}

// Keep Explorer, the release manifest and the About dialog on the same version.
fn application_resources(out: &Path) {
    println!("cargo:rerun-if-changed=icon");
    // A single letter suffix is public as e.g. 0.9.1c, revision 3 in Win32.
    let cargo_version = env!("CARGO_PKG_VERSION");
    let (version, revision) = match cargo_version.rsplit_once('-') {
        Some((base, suffix)) if suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_lowercase() => {
            (format!("{base}{suffix}"), suffix.as_bytes()[0] - b'a' + 1)
        }
        _ => (cargo_version.to_owned(), 0),
    };
    println!("cargo:rustc-env=HALCYON_VERSION={version}");
    let parts = format!(
        "{},{},{},{revision}",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let script = out.join("halcyon.rc");
    let resource = out.join("halcyon.res");
    // USER32 requires a Windows 8+ compatibility manifest for layered child windows.
    std::fs::write(
        &script,
        format!(
            r#"1 24 "native/halcyon.manifest"
{APP_ICON_ID} ICON "icon/Halcyon-VC.ico"
{TEAL_ICON_ID} ICON "icon/Halcyon.ico"
{CYBERPUNK_ICON_ID} ICON "icon/Halcyon-Cyberpunk.ico"
{ZELDA_ICON_ID} ICON "icon/Halcyon-Zelda.ico"
1 VERSIONINFO
FILEVERSION {parts}
PRODUCTVERSION {parts}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "Halcyon-Vision"
            VALUE "FileVersion", "{version}"
            VALUE "OriginalFilename", "Halcyon-Vision.exe"
            VALUE "ProductName", "Halcyon-Vision"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )
    .unwrap();
    let status = Command::new(sdk_tool("rc.exe"))
        .args(["/nologo", "/fo"])
        .arg(&resource)
        .arg(script)
        .status()
        .expect("run Windows resource compiler");
    assert!(status.success(), "Failed to compile Windows resources");
    println!("cargo:rustc-link-arg-bin=halcyon-vision={}", resource.display());
}

fn shader(dxc: &Path, out: &Path, source: &Path, entry: &str, profile: &str, symbol: &str, extra: &[&OsStr]) {
    let status = Command::new(dxc)
        .args(["-nologo", "-O3", "-T", profile, "-E", entry, "-Vn", symbol, "-Fh"])
        .arg(out.join(format!("{symbol}.h")))
        .args(extra)
        .arg(source)
        .status()
        .expect("run DXC");
    assert!(status.success(), "DXC failed for {}:{entry}", source.display());
}

fn ngu_shaders(dxc: &Path, out: &Path) {
    for entry in ["Extract", "Combine"] {
        shader(dxc, out, Path::new("shaders/ngu_color.hlsl"), entry, "cs_6_2", &format!("kNgu{entry}"), &[]);
    }
    let mut includes = String::new();
    let mut table = String::from("constexpr NguShader ngu_shaders[] = {\n");
    for mixed in [false, true] {
        for (ci, co) in [(1, 8), (1, 12), (1, 16), (8, 8), (12, 8), (12, 12), (16, 16), (8, 1), (12, 1), (16, 1)] {
            let symbol = format!("kNgu{}_{ci}_{co}", if mixed { "Half" } else { "Full" });
            let mut flags = vec![format!("-DCI={ci}"), format!("-DCO={co}"), format!("-DMIXED={}", u8::from(mixed))];
            if mixed {
                flags.push("-enable-16bit-types".into());
            }
            shader(
                dxc,
                out,
                Path::new("shaders/ngu.hlsl"),
                "CS",
                "cs_6_2",
                &symbol,
                &flags.iter().map(OsStr::new).collect::<Vec<_>>(),
            );
            writeln!(includes, "#include \"{symbol}.h\"").unwrap();
            writeln!(table, "    {{{ci}, {co}, {mixed}, {{{symbol}, sizeof({symbol})}}}},").unwrap();
        }
    }
    std::fs::write(out.join("ngu_shaders.h"), includes + &table + "};\n").unwrap();
}

fn nis_shaders(dxc: &Path, out: &Path, nis: &Path) {
    for name in ["NIS_Config.h", "NIS_Scaler.h", "NIS_Main.hlsl"] {
        println!("cargo:rerun-if-changed={}", nis.join(name).display());
    }
    // Keep the tile coordinates signed so the sampler clamps the top and left edges.
    let scaler = std::fs::read_to_string(nis.join("NIS_Scaler.h"))
        .expect("read NVIDIA Image Scaling shader")
        .replace("srcBlockStartX + px + kShift", "srcBlockStartX + NVI(px) + kShift")
        .replace("srcBlockStartY + py + kShift", "srcBlockStartY + NVI(py) + kShift");
    std::fs::write(out.join("NIS_Scaler.h"), scaler).unwrap();
    let source = out.join("NIS_Main.hlsl");
    std::fs::copy(nis.join("NIS_Main.hlsl"), &source).unwrap();
    for (symbol, mode) in [("kNisScale", "NIS_SCALER=1"), ("kNisSharpen", "NIS_SCALER=0")] {
        for (suffix, threads) in [("", "NIS_THREAD_GROUP_SIZE=256"), ("128", "NIS_THREAD_GROUP_SIZE=128")] {
            shader(
                dxc,
                out,
                &source,
                "main",
                "cs_6_2",
                &format!("{symbol}{suffix}"),
                &[
                    "-D".as_ref(),
                    mode.as_ref(),
                    "-D".as_ref(),
                    "NIS_CLAMP_OUTPUT=1".as_ref(),
                    "-D".as_ref(),
                    threads.as_ref(),
                ],
            );
        }
    }
}

fn fidelityfx_shaders(dxc: &Path, out: &Path, opticalflow: &Path) {
    let passes = [
        "prepare_luma_pass",
        "compute_luminance_pyramid_pass",
        "generate_scd_histogram_pass",
        "compute_scd_divergence_pass",
        "compute_optical_flow_advanced_pass_v5",
        "filter_optical_flow_pass_v5",
        "scale_optical_flow_advanced_pass_v5",
    ];
    let mut header = String::new();
    for (index, pass) in passes.iter().enumerate() {
        let symbol = format!("kFfxFlow{index}");
        let file = opticalflow.join(format!("internal/shaders/ffx_opticalflow_{pass}.hlsl"));
        let binary = out.join(format!("{symbol}.dxil"));
        shader(
            dxc,
            out,
            &file,
            "CS",
            "cs_6_2",
            &symbol,
            &[
                "-DFFX_GPU=1".as_ref(),
                "-DFFX_HLSL=1".as_ref(),
                "-DFFX_HALF=0".as_ref(),
                "-I".as_ref(),
                opticalflow.join("include/gpu").as_os_str(),
                "-Fo".as_ref(),
                binary.as_os_str(),
            ],
        );
        let dump = Command::new(dxc).arg("-dumpbin").arg(&binary).output().expect("reflect DXIL bindings");
        assert!(dump.status.success());
        let listing = String::from_utf8(dump.stdout).unwrap();
        let (_, resources) = listing.split_once("Resource Bindings:").unwrap();
        let mut bindings: [Vec<(&str, &str, &str)>; 6] = std::array::from_fn(|_| Vec::new());
        for line in resources.lines().skip(4) {
            let parts: Vec<_> = line.trim_start_matches(';').split_whitespace().collect();
            if parts.is_empty() {
                break;
            }
            let [name, kind, _, dimension, _, bind, count] = parts.as_slice() else {
                panic!("Unexpected DXIL binding: {line}")
            };
            let table = match (*kind, *dimension) {
                ("cbuffer", _) => 0,
                ("texture", "buf" | "r/o") => 3,
                ("texture", _) => 1,
                ("UAV", "buf" | "r/w") => 4,
                ("UAV", _) => 2,
                ("sampler", _) => 5,
                _ => panic!("Unsupported optical flow binding: {line}"),
            };
            bindings[table].push((name, bind.trim_start_matches(|c: char| !c.is_ascii_digit()), count));
        }
        writeln!(header, "#include \"{symbol}.h\"\nstatic FfxShaderBlob ffx_flow_{index}() {{\n    FfxShaderBlob blob{{}};\n    blob.data = {symbol};\n    blob.size = sizeof({symbol});\n    blob.entryName = \"CS\";").unwrap();
        for (table, (count_field, field, counts_field, spaces_field)) in [
            ("cbvCount", "ConstantBuffer", "ConstantBufferCounts", "ConstantBufferSpaces"),
            ("srvTextureCount", "SRVTexture", "SRVTextureCounts", "SRVTextureSpaces"),
            ("uavTextureCount", "UAVTexture", "UAVTextureCounts", "UAVTextureSpaces"),
            ("srvBufferCount", "SRVBuffer", "SRVBufferCounts", "SRVBufferSpaces"),
            ("uavBufferCount", "UAVBuffer", "UAVBufferCounts", "UAVBufferSpaces"),
            ("samplerCount", "Sampler", "SamplerCounts", "SamplerSpaces"),
        ]
        .into_iter()
        .enumerate()
        {
            let rows = &bindings[table];
            if rows.is_empty() {
                continue;
            }
            let names = rows.iter().map(|row| format!("\"{}\"", row.0)).collect::<Vec<_>>().join(", ");
            let indices = rows.iter().map(|row| row.1).collect::<Vec<_>>().join(", ");
            let counts = rows.iter().map(|row| row.2).collect::<Vec<_>>().join(", ");
            let plural = if table == 1 {
                "SRVTextures".to_owned()
            } else if table == 2 {
                "UAVTextures".to_owned()
            } else {
                format!("{field}s")
            };
            writeln!(header, "    static const char* names_{table}[]{{{names}}};\n    static constexpr uint32_t registers_{table}[]{{{indices}}}, counts_{table}[]{{{counts}}}, spaces_{table}[{}]{{}};\n    blob.{count_field} = {};\n    blob.bound{field}Names = names_{table};\n    blob.bound{plural} = registers_{table};\n    blob.bound{counts_field} = counts_{table};\n    blob.bound{spaces_field} = spaces_{table};", rows.len(), rows.len()).unwrap();
        }
        header.push_str("    return blob;\n}\n");
    }
    std::fs::write(out.join("ffx_flow_shaders.h"), header).unwrap();
}

fn main() {
    for name in ["HALCYON_DXC", "HALCYON_SDK_ROOT", "HALCYON_VENDOR_ROOT", "HALCYON_NVAPI_SDK"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let root = env::var_os("HALCYON_SDK_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("sdk"));
    let vendor = env::var_os("HALCYON_VENDOR_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("vendor"));
    let intel = vendor.join("intel");
    let optical = root.join("NVIDIA Optical Flow SDK").join("Optical_Flow_SDK_5.0.7");
    let ffx = root.join("AMD FSR SDK/FidelityFX-SDK-2.4.0/Kits/FidelityFX");
    let fsr1 = root.join("FidelityFX FSR v1.0.2/FidelityFX-FSR-1.0.2/ffx-fsr");
    let nis = root.join("NVIDIA Image Scaling/NVIDIAImageScaling-1.0.3/NIS");
    let rtx_video = root.join("RTX Video SDK/RTX_Video_SDK_v1.1.0");
    let nvapi_override = env::var_os("HALCYON_NVAPI_SDK");
    let nvapi = nvapi_override.as_ref().map(PathBuf::from).unwrap_or_else(|| root.join("NVIDIA NVAPI SDK/R590"));
    let opticalflow = ffx.join("framegeneration/fsr3");
    let nr_source =
        std::path::absolute(root.join("video2dlssnr/video2dlssnr-1.4.1/forwarder")).expect("video2dlssnr 1.4.1 source");
    for file in [
        optical.join("NvOFInterface/nvOpticalFlowD3D12.h"),
        optical.join("NvOFFRUC/NvOFFRUCSample/cudart_header/cuda.h"),
        opticalflow.join("internal/ffx_opticalflow.cpp"),
        fsr1.join("ffx_fsr1.h"),
        nis.join("NIS_Main.hlsl"),
        rtx_video.join("lib/Windows/x64/nvsdk_ngx_d.lib"),
        nr_source.join("nvngx_fwd.cpp"),
        intel.join("xefg_swapchain.h"),
        intel.join("xefg_swapchain_d3d12.h"),
        intel.join("xell.h"),
        intel.join("xell_d3d12.h"),
    ] {
        assert!(file.is_file(), "Missing build dependency: {} (see docs/build.md)", file.display());
    }
    application_resources(&out);
    let dxc = env::var_os("HALCYON_DXC").map(PathBuf::from).unwrap_or_else(|| sdk_tool("dxc.exe"));
    println!("cargo:rerun-if-changed={}", intel.display());
    println!("cargo:rerun-if-changed={}", nr_source.display());
    let bridge = out.join("nvngx.dll_halcyon_nr.dll");
    let compiler = cc::Build::new().cpp(true).get_compiler();
    let status = compiler
        .to_command()
        .current_dir(&out)
        .args(["/nologo", "/LD", "/MT", "/O2", "/EHsc", "/std:c++20"])
        .arg(format!("/I{}", nr_source.display()))
        .arg(format!("/I{}", std::path::absolute(rtx_video.join("include")).unwrap().display()))
        .arg(std::path::absolute("native/nr_bridge.cpp").unwrap())
        .arg(format!("/Fe:{}", bridge.display()))
        .status()
        .expect("compile NR bridge");
    assert!(status.success(), "NR bridge compilation failed");
    let build_dir = out.ancestors().find(|p| p.file_name() == Some(OsStr::new("build"))).unwrap();
    println!("cargo:rustc-env=HALCYON_PROFILE_DIR={}", build_dir.parent().unwrap().display());
    std::fs::copy(&bridge, build_dir.join("nvngx.dll_halcyon_nr.dll")).unwrap();
    println!("cargo:rerun-if-changed=shaders");
    println!("cargo:rerun-if-changed={}", opticalflow.join("internal/shaders").display());
    println!("cargo:rerun-if-changed={}", opticalflow.join("include/gpu").display());
    ngu_shaders(&dxc, &out);
    let shaders = [
        ("shaders/record.hlsl", "Pack", "cs_6_2", "kPackRecording"),
        ("shaders/upload.hlsl", "Convert", "cs_6_2", "kConvert"),
        ("shaders/decode_luma.hlsl", "SampleLuma", "cs_6_2", "kDecodeLuma"),
        ("shaders/dovi.hlsl", "ConvertDovi", "cs_6_2", "kConvertDovi"),
        ("shaders/upload.hlsl", "SampleBalance", "cs_6_2", "kSampleBalance"),
        ("shaders/dovi.hlsl", "SampleBalance", "cs_6_2", "kSampleDoviBalance"),
        ("shaders/upload.hlsl", "FinishBalance", "cs_6_2", "kFinishBalance"),
        ("shaders/upload.hlsl", "AnalyzeSmart", "cs_6_2", "kAnalyzeSmart"),
        ("shaders/upload.hlsl", "FinishSmart", "cs_6_2", "kFinishSmart"),
        ("shaders/upload.hlsl", "ConvertBalanced", "cs_6_2", "kConvertBalanced"),
        ("shaders/dovi.hlsl", "ConvertBalanced", "cs_6_2", "kConvertDoviBalanced"),
        ("shaders/present.hlsl", "Vertex", "vs_6_2", "kVertex"),
        ("shaders/present.hlsl", "Pixel", "ps_6_2", "kPixel"),
        ("shaders/present.hlsl", "SdrInHdr", "ps_6_2", "kSdrInHdr"),
        ("shaders/present.hlsl", "HdrToSdr", "ps_6_2", "kHdrToSdr"),
        ("shaders/present.hlsl", "SceneToHdr", "ps_6_2", "kSceneToHdr"),
        ("shaders/vfg_hdr.hlsl", "PackPq", "cs_6_2", "kPackPq"),
        ("shaders/vfg_hdr.hlsl", "UnpackPq", "cs_6_2", "kUnpackPq"),
        ("shaders/present.hlsl", "MotionPq", "ps_6_2", "kMotionPq"),
        ("shaders/present.hlsl", "MotionColor", "ps_6_2", "kMotionColor"),
        ("shaders/present.hlsl", "FlowOverlay", "ps_6_2", "kFlowOverlay"),
        ("shaders/neural_render.hlsl", "Prepare", "cs_6_2", "kNrPrepare"),
        ("shaders/neural_render.hlsl", "PrepareColor", "cs_6_2", "kNrPrepareColor"),
        ("shaders/neural_render.hlsl", "Composite", "cs_6_2", "kNrComposite"),
        ("shaders/flow.hlsl", "GuidePq", "cs_6_2", "kGuidePq"),
        ("shaders/flow.hlsl", "GuideColor", "cs_6_2", "kGuideColor"),
        ("shaders/flow.hlsl", "ExpandFlow", "cs_6_2", "kExpandFlow"),
        ("shaders/hud.hlsl", "Detect", "cs_6_2", "kHudDetect"),
        ("shaders/hud.hlsl", "FindRails", "cs_6_2", "kHudRails"),
        ("shaders/hud.hlsl", "FindChanges", "cs_6_2", "kHudChanges"),
        ("shaders/stabilize.hlsl", "Stabilize", "cs_6_2", "kHudStabilize"),
        ("shaders/hud.hlsl", "Separate", "cs_6_2", "kHudSeparate"),
        ("shaders/hud.hlsl", "ProxyMask", "cs_6_2", "kHudProxyMask"),
        ("shaders/hud.hlsl", "Restore", "cs_6_2", "kHudRestore"),
        ("shaders/present.hlsl", "HudBackdrop", "ps_6_2", "kHudBackdrop"),
        ("shaders/present.hlsl", "HudForeground", "ps_6_2", "kHudForeground"),
        ("shaders/memc.hlsl", "Guide", "cs_6_2", "kMemcGuide"),
        ("shaders/memc.hlsl", "Shrink", "cs_6_2", "kMemcShrink"),
        ("shaders/memc.hlsl", "Coarse", "cs_6_2", "kMemcCoarse"),
        ("shaders/memc.hlsl", "Match", "cs_6_2", "kMemcMatch"),
        ("shaders/memc.hlsl", "Resolve", "cs_6_2", "kMemcResolve"),
        ("shaders/memc.hlsl", "Polish", "cs_6_2", "kMemcPolish"),
        ("shaders/memc.hlsl", "Stabilize", "cs_6_2", "kMemcStabilize"),
        ("shaders/memc.hlsl", "Warp", "cs_6_2", "kMemcWarp"),
        ("shaders/dis.hlsl", "Prepare", "cs_6_2", "kDisPrepare"),
        ("shaders/dis.hlsl", "Reduce", "cs_6_2", "kDisReduce"),
        ("shaders/dis.hlsl", "Search", "cs_6_2", "kDisSearch"),
        ("shaders/dis.hlsl", "Densify", "cs_6_2", "kDisDensify"),
        ("shaders/dis.hlsl", "Refine", "cs_6_2", "kDisRefine"),
        ("shaders/dis.hlsl", "Resize", "cs_6_2", "kDisResize"),
    ];
    for (source, entry, profile, symbol) in shaders {
        shader(&dxc, &out, Path::new(source), entry, profile, symbol, &[]);
    }
    for file in [fsr1.join("ffx_a.h"), fsr1.join("ffx_fsr1.h")] {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    for (entry, symbol) in [("Easu", "kFsrEasu"), ("Rcas", "kFsrRcas"), ("Bicubic", "kSpatialBicubic")] {
        // FSR 1.0.2's portability header uses legacy vector conditionals.
        shader(
            &dxc,
            &out,
            Path::new("shaders/spatial.hlsl"),
            entry,
            "cs_6_2",
            symbol,
            &["-HV".as_ref(), "2018".as_ref(), "-I".as_ref(), fsr1.as_os_str()],
        );
    }
    nis_shaders(&dxc, &out, &nis);
    fidelityfx_shaders(&dxc, &out, &opticalflow);
    let ffx_source = opticalflow.join("internal/ffx_opticalflow.cpp");
    println!("cargo:rerun-if-changed={}", ffx_source.display());
    // The standalone effect only needs the DX12 size query from the umbrella
    // backend header. Avoid pulling in the general SDK/provider loader.
    let effect = std::fs::read_to_string(ffx_source)
        .unwrap()
        .replace("#include \"../../../api/internal/ffx_backends.h\"", "#include \"backend/dx12/ffx_dx12.h\"")
        .replace("GetResourceSizeFromDescription(", "ffxGetResourceSizeFromDescriptionDX12(");
    let effect_source = out.join("ffx_opticalflow_dx12.cpp");
    std::fs::write(&effect_source, effect).unwrap();
    let dx12_source = ffx.join("backend/dx12/ffx_dx12.cpp");
    println!("cargo:rerun-if-changed={}", dx12_source.display());
    let backend = std::fs::read_to_string(dx12_source)
        .unwrap()
        .replace("#define ENABLE_AGS 1", "")
        .replace("#define ENABLE_PIX_CAPTURES 1", "");
    let backend_source = out.join("ffx_dx12.cpp");
    std::fs::write(&backend_source, backend).unwrap();
    println!("cargo:rerun-if-changed=native");
    let mut native = cc::Build::new();
    let nvapi_lib = nvapi.join("amd64/nvapi64.lib");
    let with_nvapi = nvapi.join("nvapi.h").is_file() && nvapi_lib.is_file();
    if nvapi_override.is_some() {
        assert!(with_nvapi, "HALCYON_NVAPI_SDK must contain nvapi.h and amd64/nvapi64.lib");
    }
    if with_nvapi {
        println!("cargo:rerun-if-changed={}", nvapi.display());
        native.include(&nvapi).define("HALCYON_WITH_NVAPI", None);
    }
    native
        .cpp(true)
        .std("c++20")
        .flag_if_supported("/EHsc")
        .define("NOMINMAX", None)
        .define("WIN32_LEAN_AND_MEAN", None)
        .define("HALCYON_ICON_ID", Some(APP_ICON_ID))
        .define("HALCYON_TEAL_ICON_ID", Some(TEAL_ICON_ID))
        .define("HALCYON_CYBERPUNK_ICON_ID", Some(CYBERPUNK_ICON_ID))
        .define("HALCYON_ZELDA_ICON_ID", Some(ZELDA_ICON_ID))
        .define("_WINDOWS", None)
        .include(&out)
        .include("native")
        .include(&nr_source)
        .include(optical.join("NvOFFRUC/NvOFFRUCSample/cudart_header"))
        .include(optical.join("NvOFInterface"))
        .include(&intel)
        .include(rtx_video.join("include"))
        .include(&ffx)
        .include(&fsr1)
        .include(&nis)
        .include(ffx.join("backend/dx12"))
        .include(opticalflow.join("internal"))
        .file("native/gpu.cpp")
        .file("native/memc.cpp")
        .file("native/hud.cpp")
        .file("native/decode_luma.cpp")
        .file("native/neural_render.cpp")
        .file("native/gpu_usage.cpp")
        .file("native/ui.cpp")
        .file("native/reflex.cpp")
        .file("native/vfg.cpp")
        .file("native/ampere_vfg.cpp")
        .file("native/xess.cpp")
        .file("native/flow.cpp")
        .file("native/dis_flow.cpp")
        .file("native/amd_flow.cpp")
        .file("native/rtx_video.cpp")
        .file("native/vfx_super_res.cpp")
        .file("native/spatial_filter.cpp")
        .file("native/ngu_filter.cpp")
        .file(effect_source)
        .file(backend_source)
        .file(ffx.join("api/internal/ffx_assert.cpp"))
        .file(ffx.join("api/internal/ffx_object_management.cpp"))
        .file(ffx.join("api/internal/ffx_message.cpp"))
        .compile("halcyon_native");
    if with_nvapi {
        let lib = nvapi_lib.canonicalize().expect("NVIDIA NVAPI x64 library");
        println!("cargo:rustc-link-search=native={}", lib.parent().unwrap().display());
        println!("cargo:rustc-link-lib=static=nvapi64");
    }
    for library in
        ["d3d12", "dxgi", "user32", "bcrypt", "advapi32", "gdiplus", "ole32", "comctl32", "dwmapi", "uxtheme", "pdh"]
    {
        println!("cargo:rustc-link-lib={library}");
    }
    let ngx = rtx_video.join("lib/Windows/x64").canonicalize().expect("RTX Video SDK x64 libraries");
    println!("cargo:rerun-if-changed={}", ngx.join("nvsdk_ngx_d.lib").display());
    println!("cargo:rustc-link-search=native={}", ngx.display());
    println!("cargo:rustc-link-lib=static=nvsdk_ngx_d");
}
