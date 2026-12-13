use serde_json::Value;
use std::sync::LazyLock;

static FIXTURES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../tests/fixtures/dashboard-api/contracts.json"
    ))
    .unwrap()
});

pub fn check(case: &str, status: Option<u16>, body: &Value) {
    let fixture = FIXTURES
        .get(case)
        .unwrap_or_else(|| panic!("missing case {case}"));
    assert_eq!(
        status.map(u64::from),
        fixture["status"].as_u64(),
        "{case}: HTTP status"
    );
    compare(&fixture["body"], body, case);
    if let Some(paths) = fixture["exact"].as_array() {
        for path in paths {
            let path = path.as_str().unwrap();
            assert_eq!(
                body.pointer(path),
                fixture["body"].pointer(path),
                "{case}{path}"
            );
        }
    }
    if let Some(formats) = fixture["formats"].as_object() {
        for (path, format) in formats {
            let value = body.pointer(path).and_then(Value::as_str);
            assert!(
                value.is_some_and(|value| satisfies_format(value, format.as_str().unwrap())),
                "{case}{path}: invalid {format}"
            );
        }
    }
    if let Some(paths) = fixture["absent"].as_array() {
        for path in paths {
            let path = path.as_str().unwrap();
            assert!(body.pointer(path).is_none(), "{case}{path} is present");
        }
    }
}

fn satisfies_format(value: &str, format: &str) -> bool {
    match format {
        "numeric_id" => value.parse::<u64>().is_ok_and(|id| id > 0),
        "rfc3339" => chrono::DateTime::parse_from_rfc3339(value).is_ok(),
        "pg_timestamp" => {
            chrono::DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f%#z").is_ok()
        }
        "ws_id" => value
            .rsplit_once('-')
            .is_some_and(|(incarnation, sequence)| {
                incarnation.len() == 16
                    && incarnation.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && sequence.parse::<u64>().is_ok_and(|value| value > 0)
            }),
        _ => panic!("unknown fixture format {format}"),
    }
}

fn compare(expected: &Value, body: &Value, path: &str) {
    match (expected, body) {
        (Value::Object(expected), Value::Object(body)) => {
            for (key, expected) in expected {
                let path = format!("{path}/{key}");
                let actual = body
                    .get(key)
                    .unwrap_or_else(|| panic!("{path}: key missing"));
                compare(expected, actual, &path);
            }
        }
        (Value::Array(expected), Value::Array(body)) => {
            assert!(
                body.len() >= expected.len(),
                "{path}: missing array samples"
            );
            for (index, (expected, actual)) in expected.iter().zip(body).enumerate() {
                compare(expected, actual, &format!("{path}/{index}"));
            }
        }
        (Value::Null, Value::Null)
        | (Value::Bool(_), Value::Bool(_))
        | (Value::String(_), Value::String(_))
        | (Value::Number(_), Value::Number(_)) => {}
        _ => panic!("{path}: expected shape {expected}, found {body}"),
    }
}
