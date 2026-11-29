//! The indexed fold on the shapes its lookups shortcut; `Fixture::read` compares each result
//! with the linear reference fold.
use super::*;

const WRAPPED: &str =
    "<pasted_content id=\"abcd\">\n[User: ann] our original\n</pasted_content id=\"abcd\">";

#[test]
fn native_8385_indexed_fold_matches_the_linear_reference_fold() {
    let withdrawn = (Disposition::WithdrawnNotExecuted, None);
    let executed = |run| (Disposition::Executed, Some(run));
    let cases = [
        (
            "one input carrying two hashes counts once",
            vec!["[User: ann] our original"],
            vec![queue("enqueue", WRAPPED), queue("remove", WRAPPED)],
            vec![withdrawn.clone()],
        ),
        (
            "a removed input still keeps a later twin from claiming its ticket",
            vec!["again"],
            vec![
                queue("enqueue", "again"),
                queue("remove", "again"),
                user("tui", "again"),
                close(),
            ],
            vec![withdrawn.clone()],
        ),
        (
            "dequeue skips the absorbed input and keeps fifo order",
            vec!["first", "second", "third"],
            vec![
                user("ext", "external"),
                queue("enqueue", "first"),
                queue("enqueue", "second"),
                queue("enqueue", "third"),
                absorbed("second"),
                close(),
                queue("dequeue", ""),
                user("u1", "first"),
                close(),
                queue("dequeue", ""),
                user("u3", "third"),
                close(),
            ],
            vec![executed("u1"), executed("ext"), executed("u3")],
        ),
    ];
    for (case, bodies, rows, expected) in cases {
        let f = Fixture::new();
        let tickets: Vec<_> = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| f.register(&format!("index-{i}"), body))
            .collect();
        f.append(&rows);
        let proof = f.read();
        let actual: Vec<_> = tickets
            .iter()
            .map(|ticket| {
                let found = proof.iter().find(|p| p.ticket == *ticket)?;
                let run = found.run.as_ref().and_then(|run| run.native_id.as_deref());
                Some((found.disposition.clone(), run))
            })
            .collect();
        let expected: Vec<_> = expected.into_iter().map(Some).collect();
        assert_eq!(actual, expected, "{case}");
    }
}
