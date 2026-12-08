use std::path::PathBuf;

use crate::BaseDirs;
use crate::ProjectDirs;
use crate::UserDirs;
use jni::{
    Env,
    objects::{JObject, JString},
    strings::JNIStr,
};

/// The app's own folders: its data folder as home, its cache, and its
/// files folder for the rest. An app reaches no folder outside its own.
pub fn base_dirs() -> Option<BaseDirs> {
    viso_android_env::with_application(|env, context| {
        let home_dir = get_path_from_fn(env, context, jni::jni_str!("getDataDir"))?;
        let cache_dir = get_path_from_fn(env, context, jni::jni_str!("getCacheDir"))?;
        let files = get_path_from_fn(env, context, jni::jni_str!("getFilesDir"))?;
        Some(BaseDirs {
            home_dir,
            cache_dir,
            config_dir: files.clone(),
            config_local_dir: files.clone(),
            data_dir: files.clone(),
            data_local_dir: files.clone(),
            executable_dir: None,
            preference_dir: files,
            runtime_dir: None,
            state_dir: None,
        })
    })
    .ok()
    .flatten()
}

/// None: the user's shared folders are reached through the system's
/// pickers, not by path.
pub fn user_dirs() -> Option<UserDirs> {
    None
}

pub fn project_dirs_from_path(project_path: PathBuf) -> Option<ProjectDirs> {
    viso_android_env::with_application(|env, context| {
        let cache_dir = get_path_from_fn(env, context, jni::jni_str!("getCacheDir"))?;
        let config_dir = get_path_from_fn(env, context, jni::jni_str!("getFilesDir"))?;
        let config_local_dir = config_dir.clone();
        let data_dir = config_dir.clone();
        let data_local_dir = config_dir.clone();
        let preference_dir = config_dir.clone();

        Some(ProjectDirs {
            project_path,
            cache_dir,
            config_dir,
            config_local_dir,
            data_dir,
            data_local_dir,
            preference_dir,
            runtime_dir: None,
            state_dir: None,
        })
    })
    .ok()
    .flatten()
}

fn get_path_from_fn(env: &mut Env, context: &JObject, fn_name: &JNIStr) -> Option<PathBuf> {
    let file = env
        .call_method(context, fn_name, jni::jni_sig!("()Ljava/io/File;"), &[])
        .ok()?
        .l()
        .ok()?;
    let jobject = env
        .call_method(
            &file,
            jni::jni_str!("getAbsolutePath"),
            jni::jni_sig!("()Ljava/lang/String;"),
            &[],
        )
        .ok()?
        .l()
        .ok()?;
    // jni 0.22: `env.get_string` is deprecated; `JString::to_string(&env)` yields
    // a Rust `String` directly. `cast_local` safely converts the `JObject` returned
    // by `loadClass`/method calls into a `JString` (with a runtime `IsInstanceOf` check).
    let jstring = env.cast_local::<JString>(jobject).ok()?;
    Some(PathBuf::from(jstring.try_to_string(env).ok()?))
}

pub fn project_dirs_from(
    _qualifier: &str,
    _organization: &str,
    _application: &str,
) -> Option<ProjectDirs> {
    ProjectDirs::from_path(PathBuf::new())
}
