use super::*;

const LIMIT: Duration = Duration::from_secs(4);

#[test]
fn a_limit_is_told_by_the_pages_clock() {
    let watch = Watch::default();
    // The page's clock is an hour behind, and a second passes.
    let (ours, hour) = (10_000_000, 3_600_000);
    watch.read(ours - hour, ours);
    assert_eq!(watch.until(LIMIT, ours + 1_000), ours - hour + 5_000);
    // A page that shares a world with the scripts can say anything.
    for now in [i64::MIN, i64::MAX] {
        watch.read(now, ours);
        watch.until(LIMIT, ours);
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

#[test]
fn an_older_action_given_up_on_later_hides_no_doubt() {
    let watch = Watch::default();
    let (first, second) = (NonZeroU32::MIN, NonZeroU32::MAX);
    let older = watch.acting(first);
    drop(watch.acting(second));
    drop(older);
    assert!(watch.unsure(second));
}
