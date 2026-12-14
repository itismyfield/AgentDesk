use agentdesk::router_test_support::is_allowed_discord_attachment_url;

#[test]
fn discord_attachment_url_guard_allows_discord_cdn_hosts() {
    assert!(is_allowed_discord_attachment_url(
        "https://cdn.discordapp.com/attachments/1/2/file.txt"
    ));
    assert!(is_allowed_discord_attachment_url(
        "https://media.discordapp.net/attachments/1/2/image.png"
    ));
}

#[test]
fn discord_attachment_url_guard_rejects_ssrf_shapes() {
    assert!(!is_allowed_discord_attachment_url(
        "http://cdn.discordapp.com/attachments/1/2/file.txt"
    ));
    assert!(!is_allowed_discord_attachment_url(
        "https://cdn.discordapp.com.evil.test/attachments/1/2/file.txt"
    ));
    assert!(!is_allowed_discord_attachment_url(
        "https://127.0.0.1/attachments/1/2/file.txt"
    ));
    assert!(!is_allowed_discord_attachment_url("not a url"));
}
