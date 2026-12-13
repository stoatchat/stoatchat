use std::time::Duration;

use revolt_coalesced::{CoalescionService, CoalescionServiceConfig};

#[tokio::test]
async fn cancelled_leader_releases_slot() {
    let service = CoalescionService::<u32>::from_config(CoalescionServiceConfig {
        max_concurrent: Some(1),
        #[cfg(feature = "queue")]
        queue_requests: false,
        #[cfg(feature = "queue")]
        max_queue: None,
    });

    let pending = service.execute(1, std::future::pending::<()>);
    assert!(tokio::time::timeout(Duration::from_millis(10), pending).await.is_err());

    assert_eq!(service.current_task_count().await, 0);
    assert_eq!(*service.execute(2, || async { 2 }).await.unwrap(), 2);
}

#[tokio::test]
async fn panicking_leader_releases_slot() {
    let service = CoalescionService::<u32>::new();

    let svc = service.clone();
    let result = tokio::spawn(async move {
        svc.execute(1, || async { panic!("leader panicked") }).await
    })
    .await;

    assert!(result.unwrap_err().is_panic());
    assert_eq!(service.current_task_count().await, 0);
}

#[cfg(feature = "queue")]
#[tokio::test(flavor = "multi_thread")]
async fn cancelled_queued_action_does_not_block_queue() {
    let service = CoalescionService::<u32>::from_config(CoalescionServiceConfig {
        max_concurrent: Some(1),
        queue_requests: true,
        max_queue: None,
    });

    let (release, released) = tokio::sync::oneshot::channel::<()>();

    let svc = service.clone();
    let leader = tokio::spawn(async move {
        svc.execute(1, || async {
            released.await.ok();
        })
        .await
    });

    while service.current_task_count().await == 0 {
        tokio::task::yield_now().await;
    }

    let queued = service.execute(2, || async {});
    assert!(tokio::time::timeout(Duration::from_millis(10), queued).await.is_err());
    assert_eq!(service.current_queue_len().await, 0);

    release.send(()).unwrap();
    leader.await.unwrap().unwrap();

    let next = tokio::time::timeout(Duration::from_secs(1), service.execute(3, || async { 3 }));
    assert_eq!(*next.await.unwrap().unwrap(), 3);
}
