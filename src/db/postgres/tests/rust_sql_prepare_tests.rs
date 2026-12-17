use super::{TestDatabase, close_test_pool, connect_test_pool_with_max_connections_and_migrate};
use serde::Deserialize;
use sqlx::{AssertSqlSafe, Executor, SqlSafeStr};

const PREPARE_ROOTS: [&str; 4] = [
    "src/db/",
    "src/services/routines/",
    "src/services/tui_o/",
    "src/server/",
];

#[derive(Deserialize)]
struct Inventory {
    counts: Counts,
    rows: Vec<Site>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct Counts {
    candidates: usize,
    literal: usize,
    nonliteral: usize,
    unsupported_kind: usize,
    error: usize,
}

#[derive(Deserialize)]
struct Site {
    path: String,
    line: usize,
    #[serde(flatten)]
    candidate: Candidate,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Candidate {
    Literal { sql: String },
    Nonliteral,
    UnsupportedKind,
    Error { reason: String },
}

pub(super) async fn verify() {
    let cwd = std::env::current_dir().expect("locate checkout for SQL inventory");
    let root = cwd
        .ancestors()
        .find(|path| path.join("scripts/rust_sql_inventory.py").is_file())
        .expect("locate scripts/rust_sql_inventory.py in the current checkout");
    let mut command = tokio::process::Command::new("python3");
    command
        .current_dir(root)
        .arg("scripts/rust_sql_inventory.py")
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(180), command.output())
        .await
        .expect("production SQL inventory timed out")
        .expect("run production SQL inventory");
    let inventory: Inventory = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid SQL inventory: {error}; {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });

    let mut counts = Counts {
        candidates: inventory.rows.len(),
        ..Default::default()
    };
    let mut covered = [0; PREPARE_ROOTS.len()];
    let mut literals = Vec::new();
    for Site {
        path,
        line,
        candidate,
    } in inventory.rows
    {
        match candidate {
            Candidate::Literal { sql } => {
                counts.literal += 1;
                if let Some(root) = PREPARE_ROOTS
                    .iter()
                    .position(|root| path.starts_with(*root))
                {
                    covered[root] += 1;
                }
                literals.push((path, line, sql));
            }
            Candidate::Nonliteral => counts.nonliteral += 1,
            Candidate::UnsupportedKind => counts.unsupported_kind += 1,
            Candidate::Error { reason } => panic!("SQL inventory {path}:{line}: {reason}"),
        }
    }
    assert!(output.status.success(), "production SQL inventory failed");
    assert_eq!(inventory.counts.error, 0);
    assert_eq!(counts, inventory.counts);
    for (root, count) in PREPARE_ROOTS.into_iter().zip(covered) {
        assert!(count > 0, "no production literal SQL inventoried in {root}");
    }

    let fixture = TestDatabase::create().await;
    let pool = connect_test_pool_with_max_connections_and_migrate(
        &fixture.database_url,
        "production literal SQL PREPARE",
        1,
    )
    .await
    .expect("migrate SQL PREPARE fixture");
    let mut conn = pool.acquire().await.expect("get SQL PREPARE connection");
    let checked = literals.len();
    let mut failures = Vec::new();
    for (path, line, sql) in literals {
        if let Err(error) = (&mut *conn)
            .prepare(AssertSqlSafe(sql).into_sql_str())
            .await
        {
            failures.push(format!("{path}:{line}: {error}"));
        }
    }
    drop(conn);
    close_test_pool(pool, "production literal SQL PREPARE")
        .await
        .expect("close SQL PREPARE fixture pool");
    fixture.drop().await;
    assert!(
        failures.is_empty(),
        "{} of {checked} production literals failed PostgreSQL PREPARE:\n{}",
        failures.len(),
        failures.join("\n"),
    );
}
