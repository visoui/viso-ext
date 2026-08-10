//! Android: compiles the Java half of the crate into `classes.dex`, which
//! the crate embeds and loads at run time. The framework's activity it
//! calls into when present is compiled from a stub, left out of the dex:
//! the app's own class is found through the class loader the dex is loaded
//! under. Nothing to do elsewhere.

use std::{env, path::PathBuf};

const JAVA: &str = "src/os/android/FilePicker.java";
const STUB: &str = "src/os/android/stub/dev/viso/VisoActivity.java";

fn main() {
    println!("cargo:rerun-if-changed={JAVA}");
    println!("cargo:rerun-if-changed={STUB}");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "android" {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let android_jar = android_build::android_jar(None).expect("no android.jar");
    assert!(
        android_build::JavaBuild::new()
            .java_source_version(8)
            .java_target_version(8)
            .class_path(android_jar.clone())
            .classes_out_dir(out.clone())
            .file(root.join(JAVA))
            .file(root.join(STUB))
            .compile()
            .expect("javac did not run")
            .success(),
        "javac failed"
    );
    let mut classes: Vec<PathBuf> = std::fs::read_dir(out.join("dev/viso/file_picker"))
        .expect("no classes")
        .map(|entry| entry.expect("no class").path())
        .filter(|path| path.extension().is_some_and(|e| e == "class"))
        .collect();
    classes.sort();
    let mut d8 = android_build::JavaRun::new();
    d8.class_path(android_build::android_d8_jar(None).expect("no d8.jar"))
        .main_class("com.android.tools.r8.D8")
        .arg("--classpath")
        .arg(&android_jar)
        .arg("--classpath")
        .arg(&out)
        .arg("--min-api")
        .arg("26")
        .arg("--output")
        .arg(&out);
    for class in &classes {
        d8.arg(class);
    }
    assert!(d8.run().expect("d8 did not run").success(), "d8 failed");
}
