pub(super) async fn build_session_details(
    tmux_name: Option<&str>,
    cwd: Option<&str>,
    cached_session_id: Option<&str>,
    raw_session_id: Option<&str>,
    missing: &str,
) -> String {
    let binding = tmux_name.and_then(crate::services::tui_prompt_dedupe::peek_tmux_runtime_binding);
    let session_id = binding
        .as_ref()
        .and_then(|binding| binding.session_id.as_deref())
        .or(raw_session_id)
        .or(cached_session_id)
        .unwrap_or(missing);
    let transcript = binding
        .as_ref()
        .map(|binding| binding.output_path.clone())
        .or_else(|| {
            tmux_name.map(crate::services::cluster::session_matcher::expected_rollout_path_for)
        });
    let transcript_state = match transcript.as_deref().filter(|path| !path.trim().is_empty()) {
        Some(path) => match tokio::fs::metadata(path).await {
            Ok(metadata) if metadata.is_file() => "있음".to_owned(),
            Ok(_) => "없음".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "없음".to_owned(),
            Err(error) => format!("확인 불가: {error}"),
        },
        None => missing.to_owned(),
    };
    let mut text = format!(
        "- 작업 폴더(cwd): `{}`\n- 세션 번호(session_id): `{session_id}`\n- transcript: `{transcript_state}`",
        cwd.unwrap_or(missing),
    );
    if let Some(path) = transcript {
        text.push_str(&format!("\n- transcript_path: `{path}`"));
    }
    text
}
