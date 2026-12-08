//! iOS: compiles the crate's app half, which is Swift (WidgetKit's reloads
//! and ActivityKit reach no other language), with the records the widget
//! extension shares, into a static library the crate links, with the Swift
//! runtime the system carries.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const SWIFT: &[&str] = &["apple/App.swift", "ios/extensions/VisoWidget/Shared.swift"];

fn main() {
    for file in SWIFT {
        println!("cargo:rerun-if-changed={file}");
    }
    if env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "ios" {
        return;
    }
    let abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();
    let arch = match env::var("CARGO_CFG_TARGET_ARCH")
        .unwrap_or_default()
        .as_str()
    {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("viso-home-widget: no Swift target for {other}"),
    };
    let (sdk, suffix, runtime) = match abi.as_str() {
        "sim" => ("iphonesimulator", "-simulator", "iphonesimulator"),
        "macabi" => ("macosx", "-macabi", "maccatalyst"),
        // An x86_64 iOS target is the simulator's.
        _ if arch == "x86_64" => ("iphonesimulator", "-simulator", "iphonesimulator"),
        _ => ("iphoneos", "", "iphoneos"),
    };
    let target = format!("{arch}-apple-ios15.0{suffix}");
    let sdk_path = xcrun(&["--sdk", sdk, "--show-sdk-path"]);
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let library = out.join("libviso_home_widget_swift.a");
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let status = Command::new("xcrun")
        .args(["--sdk", sdk, "swiftc"])
        .args(["-emit-library", "-static", "-parse-as-library"])
        .args([
            "-module-name",
            "VisoHomeWidget",
            "-swift-version",
            "5",
            "-O",
        ])
        .args(["-target", &target])
        .arg("-sdk")
        .arg(&sdk_path)
        .arg("-module-cache-path")
        .arg(out.join("module-cache"))
        .args(SWIFT.iter().map(|file| root.join(file)))
        .arg("-o")
        .arg(&library)
        .status()
        .expect("viso-home-widget: `xcrun swiftc` did not run; Xcode is needed for iOS");
    assert!(
        status.success(),
        "viso-home-widget: compiling the Swift failed"
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=viso_home_widget_swift");
    // The Swift runtime is the system's: the SDK's stubs, without the
    // `@rpath/…` names an executable older than the system's library would
    // take, and the toolchain's compatibility libraries.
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
    // ActivityKit is iOS 16.1's: every use of it is behind an availability
    // check, so its symbols, and with them the framework, are linked weak.
    println!("cargo:rustc-link-lib=framework=WidgetKit");
    println!("cargo:rustc-link-lib=framework=Foundation");
}

/// The stubs in `swift`, in `dir`: those that name a library by `@rpath/…`
/// for an executable older than the system's library copied without those
/// names, the rest linked to.
fn system_stubs(swift: &Path, dir: &Path) -> PathBuf {
    const EARLIER: &str = "'$ld$previous$@rpath/";
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).expect("viso-home-widget: the stubs' directory");
    let entries = std::fs::read_dir(swift).expect("viso-home-widget: the SDK's Swift libraries");
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "tbd") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !text.contains(EARLIER) {
            link(&path, &dir.join(entry.file_name())).expect("viso-home-widget: a stub");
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
        std::fs::write(dir.join(entry.file_name()), kept).expect("viso-home-widget: a stub");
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
        .expect("viso-home-widget: `xcrun` did not run; Xcode is needed for Apple targets");
    assert!(
        output.status.success(),
        "viso-home-widget: `xcrun {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
