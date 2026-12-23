pub(super) fn reply_error(value: &serde_json::Value, action: &str, status: u16) -> String {
    ["error", "message"]
        .iter()
        .find_map(|key| {
            value[*key]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map_or_else(|| format!("{action} failed ({status})"), str::to_owned)
}

pub(super) fn read_json(path: &str, action: &str) -> Result<serde_json::Value, String> {
    let text = match path {
        "-" => std::io::read_to_string(std::io::stdin()),
        path => std::fs::read_to_string(path),
    };
    let text = text.map_err(|error| format!("{action}: cannot read {path}: {error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("{action}: {path} is not JSON: {error}"))
}

pub(super) fn encode_url_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[(byte >> 4) as usize]));
            encoded.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
    }
    encoded
}

pub fn handle_ismcptool(tool_names: &[String]) {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Error: cannot determine current directory: {e}");
            std::process::exit(1);
        }
    };
    let settings_path = cwd.join(".claude").join("settings.json");

    let allow_list: Vec<String> = if settings_path.exists() {
        let content = match std::fs::read_to_string(&settings_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Error: failed to read {}: {e}", settings_path.display());
                std::process::exit(1);
            }
        };
        let json: serde_json::Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Error: failed to parse {}: {e}", settings_path.display());
                std::process::exit(1);
            }
        };
        json.get("permissions")
            .and_then(|p| p.get("allow"))
            .and_then(|a| a.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    for tool_name in tool_names {
        if allow_list.iter().any(|v| v == tool_name) {
            println!("{}: registered", tool_name);
        } else {
            println!("{}: not registered", tool_name);
        }
    }
}

pub fn handle_addmcptool(tool_names: &[String]) {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Error: cannot determine current directory: {e}");
            std::process::exit(1);
        }
    };
    let settings_path = cwd.join(".claude").join("settings.json");

    // Read existing file or start with empty object
    let mut json: serde_json::Value = if settings_path.exists() {
        let content = match std::fs::read_to_string(&settings_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("Error: failed to read {}: {e}", settings_path.display());
                std::process::exit(1);
            }
        };
        match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("Error: failed to parse {}: {e}", settings_path.display());
                std::process::exit(1);
            }
        }
    } else {
        if let Some(parent) = settings_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        serde_json::json!({})
    };

    let obj = match json.as_object_mut() {
        Some(o) => o,
        None => {
            eprintln!("Error: settings.json root is not a JSON object");
            std::process::exit(1);
        }
    };

    // Add tool to permissions.allow array
    let permissions = obj
        .entry("permissions")
        .or_insert_with(|| serde_json::json!({}));
    let allow = match permissions.as_object_mut() {
        Some(o) => o,
        None => {
            eprintln!("Error: settings.json 'permissions' is not an object");
            std::process::exit(1);
        }
    }
    .entry("allow")
    .or_insert_with(|| serde_json::json!([]));
    let allow_arr = match allow.as_array_mut() {
        Some(a) => a,
        None => {
            eprintln!("Error: settings.json 'permissions.allow' is not an array");
            std::process::exit(1);
        }
    };

    // Add each tool, skipping duplicates
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for tool_name in tool_names {
        let already_exists = allow_arr
            .iter()
            .any(|v| v.as_str() == Some(tool_name.as_str()));
        if already_exists {
            skipped.push(tool_name.as_str());
        } else {
            allow_arr.push(serde_json::json!(tool_name));
            added.push(tool_name.as_str());
        }
    }

    // Save
    let content = match serde_json::to_string_pretty(&json) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: failed to serialize JSON: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = std::fs::write(&settings_path, content) {
        eprintln!("Error: failed to write {}: {e}", settings_path.display());
        std::process::exit(1);
    }

    for name in &added {
        println!("Added: {}", name);
    }
    for name in &skipped {
        println!("Already registered: {}", name);
    }
}
