//! Apple platforms: compiles the crate's StoreKit 2 half, which is Swift,
//! into a static library the crate links, with the Swift runtime the
//! system carries.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const SWIFT: &str = "apple/Store.swift";

fn main() {
    println!("cargo:rerun-if-changed={SWIFT}");
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let (platform, sdk, lowest) = match os.as_str() {
        "macos" => ("macos", "macosx", "12.0"),
        "ios" => ("ios", "iphoneos", "15.0"),
        "tvos" => ("tvos", "appletvos", "15.0"),
        _ => return,
    };
    let abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();
    let arch = match env::var("CARGO_CFG_TARGET_ARCH")
        .unwrap_or_default()
        .as_str()
    {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("viso-iap: no Swift target for {other}"),
    };
    let (sdk, suffix, runtime) = match (platform, abi.as_str()) {
        ("ios", "sim") => ("iphonesimulator", "-simulator", "iphonesimulator"),
        ("ios", "macabi") => ("macosx", "-macabi", "maccatalyst"),
        ("tvos", "sim") => ("appletvsimulator", "-simulator", "appletvsimulator"),
        // An x86_64 iOS or tvOS target is the simulator's.
        ("ios", _) if arch == "x86_64" => ("iphonesimulator", "-simulator", "iphonesimulator"),
        ("tvos", _) if arch == "x86_64" => ("appletvsimulator", "-simulator", "appletvsimulator"),
        (_, _) => (sdk, "", sdk),
    };
    let target = format!("{arch}-apple-{platform}{lowest}{suffix}");
    let sdk_path = xcrun(&["--sdk", sdk, "--show-sdk-path"]);
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let library = out.join("libviso_iap_swift.a");
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let status = Command::new("xcrun")
        .args(["--sdk", sdk, "swiftc"])
        .args(["-emit-library", "-static", "-parse-as-library"])
        .args(["-module-name", "VisoIap", "-swift-version", "5", "-O"])
        .args(["-target", &target])
        .arg("-sdk")
        .arg(&sdk_path)
        .arg("-module-cache-path")
        .arg(out.join("module-cache"))
        .arg(root.join(SWIFT))
        .arg("-o")
        .arg(&library)
        .status()
        .expect("viso-iap: `xcrun swiftc` did not run; Xcode is needed for Apple targets");
    assert!(status.success(), "viso-iap: compiling {SWIFT} failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=viso_iap_swift");
    // The Swift runtime is the system's. An executable whose lowest
    // version is below the one the system first carried a library in (Rust
    // builds for macOS 11 unless told otherwise) would name it `@rpath/…`,
    // to be found in the app as Xcode bundles it for older systems, and
    // fail to load: the stubs it links name the system's library instead.
    // They are the SDK's every one, so no search path, in whatever order
    // Cargo passes them, finds the SDK's own first. The toolchain's
    // directory holds the compatibility libraries a lowest version below
    // the runtime's asks for.
    let swift = Path::new(&sdk_path).join("usr/lib/swift");
    println!(
        "cargo:rustc-link-search=native={}",
        system_stubs(&swift, &out.join("swift-stubs")).display()
    );
    let swiftc = xcrun(&["--sdk", sdk, "--find", "swiftc"]);
    if let Some(toolchain) = Path::new(&swiftc).parent().and_then(Path::parent) {
        println!(
            "cargo:rustc-link-search=native={}",
            toolchain.join("lib/swift").join(runtime).display()
        );
    }
    println!("cargo:rustc-link-lib=framework=StoreKit");
    println!("cargo:rustc-link-lib=framework=Foundation");
}

/// The stubs in `swift`, in `dir`: those that name a library by `@rpath/…`
/// for an executable older than the system's library copied without those
/// names, the rest linked to.
fn system_stubs(swift: &Path, dir: &Path) -> PathBuf {
    const EARLIER: &str = "'$ld$previous$@rpath/";
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).expect("viso-iap: the stubs' directory");
    let entries = std::fs::read_dir(swift).expect("viso-iap: the SDK's Swift libraries");
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "tbd") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !text.contains(EARLIER) {
            link(&path, &dir.join(entry.file_name())).expect("viso-iap: a stub");
            continue;
        }
        let mut kept = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find(EARLIER) {
            kept.push_str(&rest[..at]);
            let symbol = &rest[at + 1..];
            let end = symbol.find('\'').map_or(symbol.len(), |end| end + 1);
            rest = symbol[end..].trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        }
        kept.push_str(rest);
        std::fs::write(dir.join(entry.file_name()), kept).expect("viso-iap: a stub");
    }
    dir.to_owned()
}

/// `to` standing for `from`: a symbolic link, where Xcode runs.
#[cfg(unix)]
fn link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, to)
}

#[cfg(not(unix))]
fn link(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::copy(from, to).map(drop)
}

/// What `xcrun` prints for `args`, trimmed.
fn xcrun(args: &[&str]) -> String {
    let output = Command::new("xcrun")
        .args(args)
        .output()
        .expect("viso-iap: `xcrun` did not run; Xcode is needed for Apple targets");
    assert!(
        output.status.success(),
        "viso-iap: `xcrun {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
