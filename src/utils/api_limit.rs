// audit-allow: limit_clamp_helper_definition — canonical API-limit clamp (#1698).
pub fn clamp_api_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(50).clamp(1, 2_000)
}
