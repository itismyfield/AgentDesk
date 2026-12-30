use super::*;
use std::{
    collections::HashSet,
    path::{Component, Path},
};

pub fn edited_files(workspace: &str, calls: Vec<(String, String)>) -> Vec<String> {
    let base = Path::new(workspace);
    if calls.is_empty() || !base.is_absolute() {
        return Vec::new();
    }
    let Ok(root) = base.canonicalize() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut add = |raw: &str| {
        let path = Path::new(raw);
        if raw.is_empty()
            || path.components().any(|p| p == Component::ParentDir)
            || path.is_absolute() && !path.starts_with(base) && !path.starts_with(&root)
        {
            return;
        }
        let Ok(file) = base.join(path).canonicalize() else {
            return;
        };
        let Some(relative) = file.strip_prefix(&root).ok().and_then(Path::to_str) else {
            return;
        };
        if !file.is_file()
            || private_path(relative)
            || relative.contains('\n')
            || relative.chars().any(invisible)
        {
            return;
        }
        let masked = mask_raw_secrets(relative);
        if seen.insert(masked.clone()) {
            files.push(masked);
        }
    };
    for (name, input) in calls {
        let value = tool_input_value(&input);
        let mut patch = |body: &str| {
            if body.starts_with("*** Begin Patch\n") && body.trim_end().ends_with("*** End Patch") {
                for line in body.lines().rev() {
                    for header in ["*** Update File: ", "*** Add File: ", "*** Move to: "] {
                        if let Some(path) = line.strip_prefix(header) {
                            add(path);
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
                            add(path);
                        }
                    } else {
                        add(path);
                    }
                }
            }
            _ => {}
        }
    }
    files
}
