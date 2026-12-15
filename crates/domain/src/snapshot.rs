//! Snapshot trees and their flattening.

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotNode {
    pub name: String,
    /// Creation time, seconds since the Unix epoch.
    pub created_epoch_secs: f64,
    pub children: Vec<SnapshotNode>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlatSnapshot {
    pub name: String,
    pub created_epoch_secs: f64,
}

/// Depth-first, parent-before-children flattening of a forest. Iterative, so depth is unbounded.
pub fn flatten(roots: &[SnapshotNode]) -> Vec<FlatSnapshot> {
    let mut out = Vec::new();
    let mut stack: Vec<&SnapshotNode> = roots.iter().rev().collect();
    while let Some(node) = stack.pop() {
        out.push(FlatSnapshot {
            name: node.name.clone(),
            created_epoch_secs: node.created_epoch_secs,
        });
        stack.extend(node.children.iter().rev());
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn node(name: &str, t: f64, children: Vec<SnapshotNode>) -> SnapshotNode {
        SnapshotNode {
            name: name.to_owned(),
            created_epoch_secs: t,
            children,
        }
    }

    #[test]
    fn empty_forest_flattens_to_nothing() {
        assert!(flatten(&[]).is_empty());
    }

    #[test]
    fn flattens_depth_first_parent_first() {
        let tree = vec![
            node(
                "a",
                1.0,
                vec![
                    node("a1", 2.0, vec![node("a1x", 3.0, vec![])]),
                    node("a2", 4.0, vec![]),
                ],
            ),
            node("b", 5.0, vec![]),
        ];
        let names: Vec<_> = flatten(&tree).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["a", "a1", "a1x", "a2", "b"]);
    }

    #[test]
    fn keeps_timestamps() {
        let flat = flatten(&[node("a", 120.0, vec![node("b", 60.0, vec![])])]);
        assert_eq!(flat[0].created_epoch_secs, 120.0);
        assert_eq!(flat[1].created_epoch_secs, 60.0);
    }

    #[test]
    fn handles_very_deep_chains() {
        let mut tree = node("leaf", 0.0, vec![]);
        for i in 0..50_000 {
            tree = node(&i.to_string(), 0.0, vec![tree]);
        }
        let flat = flatten(std::slice::from_ref(&tree));
        assert_eq!(flat.len(), 50_001);
        std::mem::forget(tree); // dropping a 50k-deep Box chain recursively would overflow the test stack
    }

    fn arb_tree() -> impl Strategy<Value = SnapshotNode> {
        let leaf = "[a-z]{1,3}".prop_map(|n| node(&n, 1.0, vec![]));
        leaf.prop_recursive(4, 32, 4, |inner| {
            ("[a-z]{1,3}", prop::collection::vec(inner, 0..4)).prop_map(|(n, c)| node(&n, 1.0, c))
        })
    }

    fn count(n: &SnapshotNode) -> usize {
        1 + n.children.iter().map(count).sum::<usize>()
    }

    proptest! {
        #[test]
        fn flat_length_equals_node_count(forest in prop::collection::vec(arb_tree(), 0..4)) {
            let expected: usize = forest.iter().map(count).sum();
            prop_assert_eq!(flatten(&forest).len(), expected);
        }
    }
}
