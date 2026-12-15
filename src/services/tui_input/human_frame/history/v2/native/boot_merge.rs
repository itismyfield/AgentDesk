use super::{Entry, Source, Value, json};

pub(super) fn merge_source(
    key: &Value,
    a: Option<&Source>,
    b: Option<&Source>,
) -> Result<Option<Source>, String> {
    if a.zip(b).is_some_and(|(a, b)| a != b) {
        return Err("native bound source conflicts".into());
    }
    let Some(source) = a.or(b) else {
        return Ok(None);
    };
    let expected = &key["attempt"]["source"];
    let valid = match expected["kind"].as_str() {
        Some("existing") => {
            expected["session_id"] == source.session_id
                && expected["transcript"] == json!(source.transcript)
                && expected["file"] == json!(source.file)
                && expected["offset"] == source.offset
        }
        Some("pre_source") => [
            (&expected["expected_session_id"], json!(source.session_id)),
            (&expected["expected_transcript"], json!(source.transcript)),
            (
                &expected["binding_watermark"],
                json!(source.binding_watermark),
            ),
        ]
        .iter()
        .all(|(wanted, actual)| wanted.is_null() || *wanted == actual),
        _ => false,
    };
    if !valid
        || source.target != key["attempt"]["target"]
        || source.provider != key["attempt"]["provider"]
        || source.session_id.is_empty()
        || source.file == [0, 0]
        || source.target["execution_nonce"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err("native source expectation mismatch".into());
    }
    Ok(Some(source.clone()))
}

pub(super) fn same_entry(a: &Entry, b: &Entry) -> Result<(), String> {
    let mut a = serde_json::to_value(a).map_err(|e| e.to_string())?;
    let mut b = serde_json::to_value(b).map_err(|e| e.to_string())?;
    let display = ["author", "body_hash", "header", "screen_prefix"];
    let compact = [&a, &b]
        .iter()
        .any(|v| display.iter().all(|k| v[*k].as_str() == Some("")));
    for v in [&mut a, &mut b] {
        let object = v.as_object_mut().ok_or("native receipt object missing")?;
        object.remove("events");
        object.remove("append");
        if compact {
            for key in display {
                object.remove(key);
            }
        }
    }
    if a != b {
        return Err("native receipt identity mismatch".into());
    }
    Ok(())
}

pub(super) fn merge_entry(a: Option<&Entry>, b: Option<&Entry>) -> Result<Option<Entry>, String> {
    let Some(mut entry) = a.or(b).cloned() else {
        return Ok(None);
    };
    if let Some(other) = b {
        same_entry(&entry, other)?;
        for event in &other.events {
            if event.kind.is_empty()
                || !event.key.starts_with(&format!("{}:", event.kind))
                || event.row.as_ref().is_some_and(|row| {
                    row.is_empty() || event.key != format!("{}:{row}", event.kind)
                })
            {
                return Err("native receipt event malformed".into());
            }
            if let Some(old) = entry.events.iter().find(|old| old.key == event.key) {
                if serde_json::to_value(old).map_err(|e| e.to_string())?
                    != serde_json::to_value(event).map_err(|e| e.to_string())?
                {
                    return Err("native receipt event conflicts".into());
                }
            } else {
                entry.events.push(event.clone());
            }
        }
        if entry.append.is_none() {
            entry.append = other.append.clone();
        } else if other.append.is_some()
            && serde_json::to_value(&entry.append).map_err(|e| e.to_string())?
                != serde_json::to_value(&other.append).map_err(|e| e.to_string())?
        {
            return Err("native receipt append conflicts".into());
        }
    }
    Ok(Some(entry))
}
