use super::Entry;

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
