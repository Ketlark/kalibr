use crate::config::glob_matches;

/// Why `glob` can never match a repo-relative path, or `None` when it is well formed: a glob
/// is `/`-separated, relative, without empty, `.` or `..` segments (`**` is a whole segment).
pub fn path_glob_problem(glob: &str) -> Option<String> {
    if glob.is_empty() {
        return Some("the glob is empty".to_string());
    }
    if glob.contains('\\') {
        return Some("use `/` as the separator, never `\\`".to_string());
    }
    if glob.starts_with('/') {
        return Some("the glob must be relative to the repository root".to_string());
    }
    glob.split('/').find_map(|segment| match segment {
        "" => Some("the glob has an empty segment (`//` or a trailing `/`)".to_string()),
        "." | ".." => Some(format!("the glob has a `{segment}` segment")),
        _ => None,
    })
}

/// The changed paths a work item that declares `paths` does not allow: those matching none of
/// the globs, in input order. The item file itself is always allowed.
pub fn paths_outside(globs: &[String], item_path: &str, changed: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|path| {
            path.as_str() != item_path && !globs.iter().any(|glob| glob_matches(glob, path))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
