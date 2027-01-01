use super::{Error, LOAD, oneshot, start_with};

#[tokio::test]
async fn cancelled_native_load_keeps_the_slot_until_its_thread_returns() {
    let (entered, started) = oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let mut first = Box::pin(start_with(move || {
        let _ = entered.send(());
        let _ = gate.recv();
        Err(Error::InvalidConfig)
    }));
    tokio::select! {
        result = started => result.unwrap(),
        _ = &mut first => panic!("load returned while its gate was closed"),
    }
    drop(first);
    assert_eq!(LOAD.available_permits(), 0);
    let mut next = std::pin::pin!(start_with(|| Err(Error::InvalidConfig)));
    assert!(futures_util::poll!(&mut next).is_pending());
    release.send(()).unwrap();
    assert!(matches!(next.await, Err(Error::InvalidConfig)));
}
