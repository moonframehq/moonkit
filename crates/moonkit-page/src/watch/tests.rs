use super::*;

const LIMIT: Duration = Duration::from_secs(4);

#[test]
fn a_limit_is_told_by_the_pages_clock() {
    let watch = Watch::default();
    let hour = 3_600_000;
    watch.read(ours() - hour);
    let left = watch.until(LIMIT) - (ours() - hour);
    assert!((3_000..=4_000).contains(&left), "{left}");
    // A page that shares a world with the scripts can say anything.
    for now in [i64::MIN, i64::MAX] {
        watch.read(now);
        watch.until(LIMIT);
    }
}

#[test]
fn only_an_action_without_an_answer_leaves_a_doubt() {
    let watch = Watch::default();
    let (first, second) = (NonZeroU32::MIN, NonZeroU32::MAX);
    watch.acting(first).heard();
    assert!(!watch.unsure(first));
    drop(watch.acting(first));
    assert!(watch.unsure(first));
    // The page was read again since.
    assert!(!watch.unsure(second));
}
