use super::*;

#[test]
fn cancellation_reaches_a_child_after_lock_poisoning() {
    let children = Children::default();
    let stop = CancellationToken::new();
    let result = std::panic::catch_unwind(|| {
        let mut all = children
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        all.insert("child".into(), Active {
            card: "card".into(),
            stop: stop.clone(),
            steps: HashSet::new(),
        });
        panic!("interrupted registration");
    });
    assert!(result.is_err());
    children.stop("card");
    assert!(stop.is_cancelled());
}
