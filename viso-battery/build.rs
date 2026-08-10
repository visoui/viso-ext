use std::{env, path::PathBuf};

/// The Android helper we ship: a `BroadcastReceiver` that reads `BatteryManager`
/// and forwards `ACTION_BATTERY_CHANGED` updates back into Rust.
const JAVA_FILE: &str = "src/os/android/BatteryReceiver.java";

fn main() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();

    // Only Android needs the bundled Java helper compiled to a dex.
    // Every other platform's build script is a no-op.
    if target_os == "android" {
        println!("cargo:rerun-if-changed={JAVA_FILE}");

        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let java_file = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join(JAVA_FILE);

        let android_jar_path =
            android_build::android_jar(None).expect("Failed to find android.jar");

        // Compile the .java file into a .class file.
        assert!(
            android_build::JavaBuild::new()
                .java_source_version(8)
                .java_target_version(8)
                .class_path(android_jar_path.clone())
                .classes_out_dir(out_dir.clone())
                .file(java_file)
                .compile()
                .expect("failed to acquire exit status for javac invocation")
                .success(),
            "javac invocation failed"
        );

        // Must match the `package viso.battery;` declaration in the .java file.
        let class_file = out_dir
            .join("viso")
            .join("battery")
            .join("BatteryReceiver.class");

        let d8_jar_path = android_build::android_d8_jar(None).expect("Failed to find d8.jar");

        // Convert the .class file into a dex the runtime can load
        // via `InMemoryDexClassLoader`.
        assert!(
            android_build::JavaRun::new()
                .class_path(d8_jar_path)
                .main_class("com.android.tools.r8.D8")
                .arg("--classpath")
                .arg(android_jar_path)
                .arg("--min-api")
                .arg("26")
                .arg("--output")
                .arg(&out_dir)
                .arg(&class_file)
                .run()
                .expect("failed to acquire exit status for java d8.jar invocation")
                .success(),
            "java d8.jar invocation failed"
        );
    }
}
