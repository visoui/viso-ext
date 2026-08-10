// Stub definitions to make things *compile*.

use std::path::PathBuf;

use crate::BaseDirs;
use crate::UserDirs;
use crate::ProjectDirs;

pub fn base_dirs() -> Option<BaseDirs> { None }
pub fn user_dirs() -> Option<UserDirs> { None }
pub fn project_dirs_from_path(_project_path: PathBuf) -> Option<ProjectDirs> { None }
pub fn project_dirs_from(_qualifier: &str, _organization: &str, _application: &str) -> Option<ProjectDirs> { None }
