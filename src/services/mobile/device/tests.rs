use super::*;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://mobile.example.test";
const NEW_KEY: &str = "y8J8viN4a8-OY2BasA5gRiVGGRcCvF30CvX_lq4w2Fs";
const OLD_KEY: &str = "BXWBcEpyGxqgB0COf3sIG3nnCZcjOIAJOy9YNjRKh-A";
const LINK: &str = concat!(
    "eyJ0eXAiOiJhZGstbGluaytqd3QiLCJhbGciOiJFUzI1NiIsImp3ayI6eyJrdHkiOiJFQyIsImNydiI6IlAtMjU2",
    "IiwieCI6ImRiMEZBZmpNNm5sQ0pQdnJ3UnhINUU4WGNzZ1NnY1pwQklqSTFjUjQ1M0kiLCJ5IjoiN2s0QnQ2cDkx",
    "NXpKSF9GVjJOaUFVV1hpQWYtT2todXZEdUNqX3VOR0lzVSJ9fQ.eyJhdWQiOiJodHRwczovL21vYmlsZS5leGFtc",
    "GxlLnRlc3QiLCJpYXQiOjE4MDAwMDAwMDAsIm5ld19rZXlfdGh1bWJwcmludCI6Ink4Sjh2aU40YTgtT1kyQmFzQ",
    "TVnUmlWR0dSY0N2RjMwQ3ZYX2xxNHcyRnMifQ.qPOY0SOqs-jlqdACDv2rNVzDYJjRYvD_NFvQ-tE3BkB9ORM_wZ",
    "ykC6bNe6LEaDWxGLmiy1E74zsPFq0MNiF6xw",
);
const PAIRING: &str = concat!(
    "eyJ0eXAiOiJkcG9wK2p3dCIsImFsZyI6IkVTMjU2IiwiandrIjp7Imt0eSI6IkVDIiwiY3J2IjoiUC0yNTYiLCJ4",
    "IjoiSlVWTWFuRDdzZ3Axbk1ZU284NVIzQlZoZVYxNXlGYlpneXBucDRxV2R3OCIsInkiOiIwNmlQdEh2aWZCRE91",
    "TDROTWRsbDFPa3ZrVlhJOGkwQ0ZPVFhqUE9KbkRZIn19.eyJodG0iOiJQT1NUIiwiaHR1IjoiaHR0cHM6Ly9tb2J",
    "pbGUuZXhhbXBsZS50ZXN0L2FwaS9tb2JpbGUvdjIvcGFpcmluZ3MiLCJpYXQiOjE4MDAwMDAwMDAsImp0aSI6IjN",
    "mMGMyYTZlLTViMWQtNGM3ZS05YTIxLTZkOGU0YjdmMWMwMSIsImJvZHlfc2hhMjU2IjoibGQ0Wl8zdDhOU3AzWER",
    "fMUdiaXEyaGlLUHBBdW50dUpzLUphN0xaRnVTTSJ9.XqlJsUXwTGFW6kPwjxc2O8LIClqgEdCJ9MyrHy4osGG2iV",
    "Lux6gGT0I70s-bLhGVuSsR0v-n-MVAsJ_vs7GcmA",
);

fn pairing_body(name: &str) -> String {
    format!(r#"{{"device_name":"{name}","link_proof":"{LINK}"}}"#)
}

fn verified(token: &str, method: &str, body: &str, now: i64) -> Result<String, Refused> {
    let url = format!("{ORIGIN}/api/mobile/v2/pairings");
    let request = SignedRequest {
        method,
        url: &url,
        body: body.as_bytes(),
    };
    verify_request(token, &request, now).map(|proof| proof.key_thumbprint)
}

#[test]
fn published_example_verifies_and_each_changed_part_is_refused() {
    let body = pairing_body("시험용 폰");
    for at in [NOW - 60, NOW, NOW + 60] {
        assert_eq!(verified(PAIRING, "POST", &body, at), Ok(NEW_KEY.into()));
    }
    let late = verified(PAIRING, "POST", &body, NOW + 61);
    assert_eq!(late, Err(Refused::ClockSkew));
    let renamed = verified(PAIRING, "POST", &pairing_body("시험용 펀"), NOW);
    assert_eq!(renamed, Err(Refused::BodyMismatch));
    assert_eq!(verified(PAIRING, "GET", &body, NOW), Err(Refused::Invalid));
    assert_eq!(verified(LINK, "POST", &body, NOW), Err(Refused::Invalid));
    let (message, signature) = PAIRING.rsplit_once('.').unwrap();
    let (_, other_signature) = LINK.rsplit_once('.').unwrap();
    assert_ne!(signature, other_signature);
    let resigned = format!("{message}.{other_signature}");
    assert_eq!(
        verified(&resigned, "POST", &body, NOW),
        Err(Refused::Invalid)
    );

    assert_eq!(
        verify_link(LINK, ORIGIN, NEW_KEY, NOW),
        Some(OLD_KEY.into())
    );
    for (audience, key, now) in [
        ("https://other.example.test", NEW_KEY, NOW),
        (ORIGIN, OLD_KEY, NOW),
        (ORIGIN, NEW_KEY, NOW + 61),
    ] {
        assert_eq!(verify_link(LINK, audience, key, now), None);
    }
    assert_eq!(verify_link(PAIRING, ORIGIN, NEW_KEY, NOW), None);
}
