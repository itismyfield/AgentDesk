use super::*;
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut values = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter_map(|(name, value)| (name == key).then_some(value));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

pub(in crate::services::discord) fn prepare_handoff(
    request: &str,
    nonce: &str,
) -> Result<String, RestartReportError> {
    let field = |key| field(request, key);
    let generation = super::super::runtime_store::process_generation();
    if field("report_generation").and_then(|value| value.parse().ok()) != Some(generation) {
        return Ok(String::new());
    }
    let (Some(provider), Some(channel_id)) = (
        field("report_provider").and_then(ProviderKind::from_str),
        field("report_channel")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id != 0),
    ) else {
        return Ok(String::new());
    };
    let context = RestartReportContext {
        provider,
        channel_id,
        current_msg_id: field("report_message")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| *id != 0),
        channel_name: None,
    };
    let attempt = RestartAttempt(nonce.to_owned());
    let path =
        bound_path(&context.provider, channel_id, nonce).ok_or("restart report unavailable")?;
    let _lock = lock_restart_report_path(&path)?;
    if let Some(report) = load_report(&path)? {
        if report.attempt != attempt
            || report.generation != generation
            || report.provider_kind().as_ref() != Some(&context.provider)
            || report.channel_id != context.channel_id
            || report.current_msg_id != context.current_msg_id
        {
            return Err("restart handoff changed".into());
        }
    } else {
        write_restart_report(&path, &context, None, &attempt, None)?;
    }
    Ok(format!(
        "report_provider={}\nreport_channel={channel_id}\nreport_generation={generation}\nreport_message={}\n",
        context.provider.as_str(),
        context.current_msg_id.unwrap_or_default()
    ))
}
