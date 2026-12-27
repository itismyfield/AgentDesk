use super::*;

#[test]
fn startup_health_snapshot_uses_published_port_and_boot_fallback() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    isolated(|| {
        let fixture = Fixture::new();
        let first = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let second = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second_port = second.local_addr().unwrap().port();
        let initial = format!("server: {{host: 127.0.0.1, port: {first_port}}}");
        let disk = format!("server: {{host: 127.0.0.1, port: {second_port}}}");
        drop((first, second));
        unsafe { std::env::set_var("AGENTDESK_API_URL", "http://remote-target.invalid") };
        let options = DoctorOptions {
            fix: false,
            json: true,
            allow_restart: false,
            allow_remote: false,
            profile: None,
            run_context: RunContext::StartupOnce,
            artifact_path: None,
        };
        fixture.write(&initial);
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{first_port}")
        );
        fixture.install(&initial, &disk);
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{first_port}")
        );
        fixture.reload();
        assert_eq!(
            fetch_health_snapshot(&options).base,
            format!("http://127.0.0.1:{second_port}")
        );
    });
}

#[test]
fn doctor_reads_unhealthy_service_unavailable_without_logging_the_body() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    isolated(|| {
        let fixture = Fixture::new();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let config =
            format!("server: {{host: 127.0.0.1, port: {port}, auth_token: fixture-doctor-auth}}");
        fixture.write(&config);
        let options = DoctorOptions {
            fix: false,
            json: true,
            allow_restart: false,
            allow_remote: false,
            profile: None,
            run_context: RunContext::StartupOnce,
            artifact_path: None,
        };
        let marker = "fixture-diagnostic-body";
        let body = json!({
            "status": "unhealthy",
            "version": "fixture",
            "ok": false,
            "db": true,
            "server_up": true,
            "degraded_reasons": ["no_providers_registered"],
            "providers": [],
            "diagnostic": marker.repeat(512),
        });
        let mut healthy = body.clone();
        healthy["status"] = json!("healthy");
        let mut malformed = body.clone();
        malformed["degraded_reasons"] = json!([false]);
        let unavailable = "503 Service Unavailable";
        let detail = "/api/health/detail";
        let fallback = "/api/health";
        let cases = [
            (detail, unavailable, body.to_string()),
            (detail, unavailable, healthy.to_string()),
            (detail, unavailable, malformed.to_string()),
            (detail, unavailable, format!("not JSON {marker}")),
            (detail, "401 Unauthorized", body.to_string()),
            (detail, "403 Forbidden", body.to_string()),
            (detail, "404 Not Found", marker.into()),
            (fallback, unavailable, body.to_string()),
            (fallback, unavailable, body.to_string()),
            (detail, "", String::new()),
        ];
        let server = std::thread::spawn(move || {
            for (path, status, payload) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(WAIT_CAP)).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut header = String::new();
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    header.push_str(&line);
                }
                drop(reader);
                assert!(header.starts_with(&format!("GET {path} HTTP/1.1")));
                assert!(
                    header
                        .to_ascii_lowercase()
                        .contains("authorization: bearer fixture-doctor-auth")
                );
                if !status.is_empty() {
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    ).unwrap();
                    stream.flush().unwrap();
                }
            }
        });

        let check = |snapshot: &HealthSnapshot| {
            assert!(snapshot.body.is_some());
            assert!(snapshot.error.is_none() && snapshot.failure.is_none());
            assert!(!snapshot_is_healthy(snapshot));
            let server_check = runtime_checks::check_server_running(snapshot);
            let bot_check = discord_checks::check_discord_bot(snapshot);
            let reasons_check = runtime_checks::check_degraded_reasons(snapshot);
            assert!(server_check.detail.starts_with("unhealthy"));
            assert!(bot_check.detail.contains("no providers registered"));
            assert!(
                reasons_check
                    .detail
                    .contains("no providers are currently registered")
            );
            for result in [server_check, bot_check, reasons_check] {
                assert!(!serde_json::to_string(&result).unwrap().contains(marker));
            }
        };
        check(&fetch_health_snapshot(&options));
        for code in [503, 503, 503, 401, 403] {
            let snapshot = fetch_health_snapshot(&options);
            assert!(snapshot.body.is_none());
            assert!(
                matches!(snapshot.failure, Some(HealthFailure::Status(status)) if status == code)
            );
            assert!(!snapshot.error.unwrap().contains(marker));
        }
        check(&fetch_health_snapshot(&options));
        let base = format!("http://127.0.0.1:{port}");
        assert_eq!(
            crate::cli::client::get_json_at(&base, fallback, false)
                .unwrap_err()
                .status,
            Some(503)
        );
        let transport = fetch_health_snapshot(&options);
        assert!(transport.body.is_none() && transport.failure.is_none());
        assert!(
            runtime_checks::check_server_running(&transport)
                .detail
                .starts_with("unreachable")
        );
        join_within(server, WAIT_CAP);
    });
}
