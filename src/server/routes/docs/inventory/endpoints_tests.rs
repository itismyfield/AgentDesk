mod public_surfaces {
    mod tests {
        #[test]
        fn root_mounted_control_surfaces_are_listed_with_their_auth_boundary() {
            let endpoints = super::super::super::all_endpoints();
            for (method, path, required_phrases) in [
                (
                    "GET",
                    "/ws",
                    &[
                        "Mounted when the dashboard is enabled",
                        "one-use `ticket` query parameter",
                        "Authorization: Bearer",
                        "configured peer filter",
                    ][..],
                ),
                (
                    "POST",
                    "/tui/send",
                    &[
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Send user input",
                    ][..],
                ),
                (
                    "POST",
                    "/tui/wait",
                    &[
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Wait for the active TUI session",
                    ][..],
                ),
                (
                    "POST",
                    "/hooks/{provider}/{event}",
                    &[
                        "Mounted when the provider hook receiver is configured",
                        "Only loopback peers",
                        "valid configured Bearer token",
                        "when `server.auth_token` is unset, loopback is required",
                        "Receive a provider lifecycle hook",
                    ][..],
                ),
            ] {
                let endpoint = endpoints
                    .iter()
                    .find(|endpoint| endpoint.method == method && endpoint.path == path)
                    .unwrap_or_else(|| panic!("missing {method} {path}"));
                for phrase in required_phrases {
                    assert!(
                        endpoint.description.contains(phrase),
                        "{method} {path} description missing {phrase:?}"
                    );
                }
                if path == "/ws" {
                    let ticket = endpoint
                        .params
                        .get("ticket")
                        .expect("missing ticket parameter");
                    assert!(ticket.description.contains("One-use, 15-second"));
                    assert!(
                        ticket
                            .description
                            .contains("bound to the request Origin and Host")
                    );
                }
            }
        }
    }
}
