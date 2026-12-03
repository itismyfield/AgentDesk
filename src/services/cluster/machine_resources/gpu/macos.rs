use super::GpuResources;

#[cfg(target_os = "macos")]
pub(super) async fn collect() -> Option<Vec<GpuResources>> {
    let output = super::command(
        "/usr/sbin/ioreg",
        &["-r", "-d", "1", "-c", "IOAccelerator", "-a"],
    )
    .await?;
    parse(&output)
}

fn parse(output: &[u8]) -> Option<Vec<GpuResources>> {
    let root = plist::Value::from_reader_xml(output).ok()?;
    let rows = root.as_array()?;
    Some(
        rows.iter()
            .filter_map(|row| {
                let row = row.as_dictionary()?;
                let name = row
                    .get("model")
                    .and_then(plist::Value::as_string)
                    .or_else(|| row.get("IOClass").and_then(plist::Value::as_string))?;
                let stats = row
                    .get("PerformanceStatistics")
                    .and_then(plist::Value::as_dictionary);
                let shared_memory = name.starts_with("Apple ")
                    || row
                        .get("IOClass")
                        .and_then(plist::Value::as_string)
                        .is_some_and(|class| class.starts_with("AGX"));
                let number = |key: &str| {
                    stats
                        .and_then(|s| s.get(key))
                        .and_then(plist::Value::as_unsigned_integer)
                };
                Some(GpuResources {
                    name: name.into(),
                    usage_percent: number("Device Utilization %")
                        .map(|v| v as f32)
                        .and_then(super::super::valid_percent),
                    memory_used_bytes: shared_memory
                        .then(|| number("In use system memory"))
                        .flatten(),
                    // Apple Silicon uses unified memory. No invented VRAM capacity.
                    memory_total_bytes: None,
                    shared_memory,
                })
            })
            .collect(),
    )
}
