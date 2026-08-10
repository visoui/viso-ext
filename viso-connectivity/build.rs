use std::{env, path::PathBuf};

/// The Android helper we ship: reads `ConnectivityManager` capabilities and
/// forwards default-network changes back into Rust.
const JAVA_FILE: &str = "src/os/android/ConnectivityReceiver.java";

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

        // Must match the `package viso.connectivity;` declaration in the .java
        // file. The helper's anonymous `NetworkCallback` compiles to nest-mate
        // classes (`ConnectivityReceiver$1.class`, ...), so we hand d8 every
        // `.class` file in the package directory, not just the outer class.
        let class_dir = out_dir.join("viso").join("connectivity");
        let class_files: Vec<PathBuf> = std::fs::read_dir(&class_dir)
            .expect("failed to read compiled class directory")
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "class"))
            .collect();
        assert!(
            !class_files.is_empty(),
            "no compiled .class files found in {}",
            class_dir.display()
        );

        let d8_jar_path = android_build::android_d8_jar(None).expect("Failed to find d8.jar");

        // Convert the .class files into a dex the runtime can load
        // via `InMemoryDexClassLoader`.
        let mut d8 = android_build::JavaRun::new();
        d8.class_path(d8_jar_path)
            .main_class("com.android.tools.r8.D8")
            .arg("--classpath")
            .arg(android_jar_path)
            .arg("--min-api")
            .arg("26")
            .arg("--output")
            .arg(&out_dir);
        for class_file in &class_files {
            d8.arg(class_file);
        }
        assert!(
            d8.run()
                .expect("failed to acquire exit status for java d8.jar invocation")
                .success(),
            "java d8.jar invocation failed"
        );
    }
}
