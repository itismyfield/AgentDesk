use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DagError {
    DuplicateNode(String),
    MissingDependency { node: String, dependency: String },
    RepeatedDependency { node: String, dependency: String },
    Cycle(Vec<String>),
}

pub fn insert_node<'a>(indexed: &mut HashMap<&'a str, usize>, id: &'a str) -> Result<(), DagError> {
    let index = indexed.len();
    if indexed.insert(id, index).is_some() {
        return Err(DagError::DuplicateNode(id.to_owned()));
    }
    Ok(())
}

pub fn validate_dependencies<'a>(
    ids: &HashMap<&str, usize>,
    nodes: impl IntoIterator<Item = (&'a str, &'a [String])>,
) -> Result<(), DagError> {
    let mut names = vec![""; ids.len()];
    let mut edges = vec![Vec::new(); ids.len()];
    for (id, dependencies) in nodes {
        let index = ids[id];
        names[index] = id;
        let mut seen = HashSet::new();
        for dependency in dependencies {
            let Some(&next) = ids.get(dependency.as_str()) else {
                return Err(DagError::MissingDependency {
                    node: id.into(),
                    dependency: dependency.clone(),
                });
            };
            if !seen.insert(next) {
                return Err(DagError::RepeatedDependency {
                    node: id.into(),
                    dependency: dependency.clone(),
                });
            }
            edges[index].push(next);
        }
    }
    if let Some(cycle) = find_cycle(&edges) {
        return Err(DagError::Cycle(
            cycle
                .into_iter()
                .map(|node| names[node].to_owned())
                .collect(),
        ));
    }
    Ok(())
}

// Iterative DFS returns the actual back-edge path without recursing on long graphs.
pub fn find_cycle(edges: &[Vec<usize>]) -> Option<Vec<usize>> {
    let mut color = vec![0; edges.len()];
    for root in 0..edges.len() {
        if color[root] != 0 {
            continue;
        }
        color[root] = 1;
        let mut stack = vec![(root, 0)];
        while let Some((node, edge)) = stack.last_mut() {
            let Some(&next) = edges[*node].get(*edge) else {
                color[*node] = 2;
                stack.pop();
                continue;
            };
            *edge += 1;
            if color[next] == 1 {
                let start = stack.iter().position(|(id, _)| *id == next).unwrap_or(0);
                return Some(
                    stack[start..]
                        .iter()
                        .map(|(id, _)| *id)
                        .chain(std::iter::once(next))
                        .collect(),
                );
            }
            if color[next] == 0 {
                color[next] = 1;
                stack.push((next, 0));
            }
        }
    }
    None
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Readiness<'a> {
    pub ready: Vec<&'a str>,
    pub unmet: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Readiness<'a> {
    pub fn sole_blockers(&self) -> HashMap<&'a str, usize> {
        let mut counts = HashMap::new();
        for unmet in self.unmet.values() {
            if let [only] = unmet.as_slice() {
                *counts.entry(*only).or_insert(0) += 1;
            }
        }
        counts
    }
}

pub fn ready<'a>(
    nodes: impl Iterator<Item = (&'a str, &'a [String])>,
    done: impl Fn(&str) -> bool,
    held: impl Fn(&str) -> bool,
) -> Readiness<'a> {
    let mut readiness = Readiness::default();
    for (id, dependencies) in nodes.filter(|(id, _)| !done(id) && !held(id)) {
        let unmet: Vec<_> = (dependencies.iter().map(String::as_str))
            .filter(|dependency| !done(dependency))
            .collect();
        if unmet.is_empty() {
            readiness.ready.push(id);
        } else {
            readiness.unmet.insert(id, unmet);
        }
    }
    readiness
}

pub fn reachable<'a>(start: &'a str, edges: &HashMap<&'a str, Vec<&'a str>>) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let mut open = vec![start];
    while let Some(node) = open.pop() {
        for next in edges.get(node).into_iter().flatten() {
            if found.insert(*next) {
                open.push(next);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_accepts_shared_predecessors_and_rejects_a_real_back_edge() {
        let dependencies = [
            vec![],
            vec!["a".into()],
            vec!["a".into()],
            vec!["b".into(), "c".into()],
        ];
        let names = ["a", "b", "c", "d"];
        let mut ids = HashMap::new();
        for name in names {
            insert_node(&mut ids, name).unwrap();
        }
        assert!(
            validate_dependencies(
                &ids,
                names
                    .into_iter()
                    .zip(dependencies.iter().map(Vec::as_slice))
            )
            .is_ok()
        );
        let mut cycle = dependencies;
        cycle[0] = vec!["d".into()];
        assert_eq!(
            validate_dependencies(&ids, names.into_iter().zip(cycle.iter().map(Vec::as_slice)))
                .unwrap_err(),
            DagError::Cycle(vec!["a".into(), "d".into(), "b".into(), "a".into()])
        );
        assert!(validate_dependencies(&HashMap::new(), std::iter::empty()).is_ok());
    }

    #[test]
    fn dag_ready_skips_done_and_held_nodes_and_counts_sole_blockers() {
        let nodes: [(&str, Vec<String>); 5] = [
            ("a", vec![]),
            ("b", vec!["a".into()]),
            ("c", vec!["b".into()]),
            ("d", vec!["b".into(), "e".into()]),
            ("e", vec![]),
        ];
        let listed = || nodes.iter().map(|(id, needs)| (*id, needs.as_slice()));
        let readiness = ready(listed(), |id| id == "a", |id| id == "e");
        assert_eq!(readiness.ready, ["b"]);
        assert_eq!(readiness.unmet["d"], ["b", "e"]);
        assert_eq!(readiness.sole_blockers(), HashMap::from([("b", 1)]));
    }

    #[test]
    fn dag_reachable_follows_edges_through_a_cycle_once() {
        let edges = HashMap::from([("a", vec!["b", "c"]), ("b", vec!["d"]), ("d", vec!["b"])]);
        assert_eq!(reachable("a", &edges), BTreeSet::from(["b", "c", "d"]));
        assert!(reachable("c", &edges).is_empty());
    }
}
