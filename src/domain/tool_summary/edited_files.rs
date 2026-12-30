use super::*;
use std::{
    collections::HashSet,
    path::{Component, Path},
};

// None means the previous AI worked in another directory. Never resolve its
// relative patch paths against a different checkout of the same repository.
pub fn edited_files(workspace: &str, calls: Vec<(String, String, String)>) -> Option<Vec<String>> {
    let base = Path::new(workspace);
    if calls.is_empty() || !base.is_absolute() {
        return Some(Vec::new());
    }
    let Ok(root) = base.canonicalize() else {
        return Some(Vec::new());
    };
    let mut checked = HashSet::new();
    for (cwd, _, _) in &calls {
        if checked.insert(cwd) && cwd != workspace {
            let previous = Path::new(cwd);
            if !previous.is_absolute() || previous.canonicalize().ok().as_ref() != Some(&root) {
                return None;
            }
        }
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut add = |raw: &str, removed: bool| {
        let path = Path::new(raw);
        if raw.is_empty()
            || path.components().any(|p| p == Component::ParentDir)
            || path.is_absolute() && !path.starts_with(base) && !path.starts_with(&root)
        {
            return;
        }
        let target = base.join(path);
        let file = match target.canonicalize() {
            Ok(file) if file.is_file() => file,
            Err(err)
                if removed
                    && err.kind() == std::io::ErrorKind::NotFound
                    && !target.is_symlink() =>
            {
                let Some(parent) = target.parent().and_then(|p| p.canonicalize().ok()) else {
                    return;
                };
                let Some(name) = target.file_name() else {
                    return;
                };
                parent.join(name)
            }
            _ => return,
        };
        let Some(relative) = file.strip_prefix(&root).ok().and_then(Path::to_str) else {
            return;
        };
        if private_path(relative) || relative.contains('\n') || relative.chars().any(invisible) {
            return;
        }
        let masked = mask_raw_secrets(relative);
        if seen.insert(masked.clone()) {
            files.push(masked);
        }
    };
    for (_, name, input) in calls {
        let value = tool_input_value(&input);
        let mut patch = |body: &str| {
            if body.starts_with("*** Begin Patch\n") && body.trim_end().ends_with("*** End Patch") {
                let mut moved = false;
                for line in body.lines().rev() {
                    for header in [
                        "*** Update File: ",
                        "*** Add File: ",
                        "*** Move to: ",
                        "*** Delete File: ",
                    ] {
                        if let Some(path) = line.strip_prefix(header) {
                            add(
                                path,
                                header == "*** Delete File: "
                                    || moved && header == "*** Update File: ",
                            );
                            moved = header == "*** Move to: ";
                        }
                    }
                }
            }
        };
        match tool_key(&name).as_str() {
            "apply_patch" => patch(
                value
                    .as_str()
                    .or_else(|| field(&value, &["patch", "input"]))
                    .unwrap_or(&input),
            ),
            "exec" => code_mode::literal_patches(value.as_str().unwrap_or(&input), patch),
            _ if matches!(class(&name).as_str(), "Edit" | "Write") => {
                if let Some(path) = field(&value, &["file_path", "path", "Path", "notebook_path"]) {
                    if let Some(cwd) = field(&value, &["workdir", "cwd"]) {
                        if let Some(path) = Path::new(cwd).join(path).to_str() {
                            add(path, false);
                        }
                    } else {
                        add(path, false);
                    }
                }
            }
            _ => {}
        }
    }
    Some(files)
}
