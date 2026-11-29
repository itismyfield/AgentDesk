//! The fold's hash index against the linear `same_body` scan it replaces.
use super::*;

fn hashes(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[test]
fn native_8385_index_candidates_equal_a_linear_same_body_scan() {
    // Two hashes per wrapped frame, a hash shared across inputs and a repeated body.
    let bodies = [
        hashes(&["b"]),
        hashes(&["a", "x"]),
        hashes(&["a"]),
        hashes(&["c"]),
        hashes(&["x", "a"]),
        hashes(&["b"]),
    ];
    let mut index = BodyIndex::default();
    for (at, body) in bodies.iter().enumerate() {
        index.push(at, body);
    }
    let queries = [
        vec!["a", "x"],
        vec!["x", "a"],
        vec!["c", "b"],
        vec!["a", "a"],
        vec!["z"],
        vec![],
    ];
    for query in queries.map(|query| hashes(&query)) {
        let linear: Vec<usize> = (0..bodies.len())
            .filter(|&at| same_body(&bodies[at], &query))
            .collect();
        assert_eq!(index.candidates(&query), linear, "query={query:?}");
    }
}
