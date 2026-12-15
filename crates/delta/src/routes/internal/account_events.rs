//! Tests for account lifecycle events published to the billing exchange

use std::time::Duration;

use lapin::{
    Channel,
    options::{BasicGetOptions, QueueBindOptions, QueueDeclareOptions},
    types::FieldTable,
};
use revolt_database::{EmailVerification, iso8601_timestamp::Timestamp};
use revolt_models::v0::AccountEvent;
use rocket::http::{ContentType, Status};

use crate::{rocket, util::test::TestHarness};

/// A private queue receiving every account event published from now on
async fn listen(harness: &TestHarness) -> (Channel, String) {
    let channel = harness.amqp.connection().create_channel().await.unwrap();
    let queue = channel
        .queue_declare(
            "".into(),
            QueueDeclareOptions {
                exclusive: true,
                auto_delete: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await
        .unwrap();
    let name = queue.name().to_string();
    let exchange = revolt_config::config()
        .await
        .api
        .entitlements
        .account_events_exchange
        .expect("account_events_exchange must be configured for tests");
    channel
        .queue_bind(
            name.clone().into(),
            exchange.into(),
            "account.#".into(),
            QueueBindOptions::default(),
            FieldTable::default(),
        )
        .await
        .unwrap();
    (channel, name)
}

/// Collect this user's events, in order, until `count` have arrived
async fn events_for(
    (channel, queue): &(Channel, String),
    user_id: &str,
    count: usize,
) -> Vec<(String, AccountEvent)> {
    let mut events = vec![];
    for _ in 0..100 {
        match channel
            .basic_get(queue.clone().into(), BasicGetOptions { no_ack: true })
            .await
            .unwrap()
        {
            Some(message) => {
                let event: AccountEvent = serde_json::from_slice(&message.data).unwrap();
                if event.user_id() == user_id {
                    events.push((message.routing_key.to_string(), event));
                    if events.len() == count {
                        return events;
                    }
                }
            }
            None => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("expected {count} events for {user_id}, got {events:?}");
}

#[rocket::async_test]
async fn disabling_publishes_disabled() {
    let harness = TestHarness::new().await;
    let listener = listen(&harness).await;
    let (mut account, _, user) = harness.new_user().await;

    account.disable(&harness.db).await.unwrap();

    assert_eq!(
        events_for(&listener, &user.id, 1).await,
        vec![(
            "account.disabled".to_string(),
            AccountEvent::Disabled {
                user_id: user.id.clone()
            }
        )]
    );
}

#[rocket::async_test]
async fn deletion_publishes_scheduled_then_deleted() {
    let harness = TestHarness::new().await;
    let listener = listen(&harness).await;
    let (mut account, _, user) = harness.new_user().await;

    account.schedule_deletion(&harness.db).await.unwrap();
    account.mark_deleted(&harness.db).await.unwrap();

    let events = events_for(&listener, &user.id, 3).await;
    let keys: Vec<&str> = events.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "account.disabled",
            "account.deletion_scheduled",
            "account.deleted"
        ]
    );
    assert!(matches!(
        &events[1].1,
        AccountEvent::DeletionScheduled { after, .. } if *after > Timestamp::now_utc()
    ));
}

#[rocket::async_test]
async fn suspension_publishes_suspended_with_end() {
    let harness = TestHarness::new().await;
    let listener = listen(&harness).await;
    let (_, _, mut user) = harness.new_user().await;

    user.suspend(&harness.db, Some(7), None).await.unwrap();

    let events = events_for(&listener, &user.id, 2).await;
    assert_eq!(events[0].0, "account.disabled");
    assert!(matches!(
        &events[1].1,
        AccountEvent::Suspended { until: Some(until), .. } if *until > Timestamp::now_utc()
    ));
}

#[rocket::async_test]
async fn verifying_a_new_email_publishes_the_change() {
    let harness = TestHarness::new().await;
    let listener = listen(&harness).await;
    let (mut account, _, user) = harness.new_user().await;

    account.verification = EmailVerification::Moving {
        new_email: "moved@stoat.chat".into(),
        token: format!("move-{}", user.id),
        expiry: Timestamp::now_utc()
            .checked_add(revolt_database::iso8601_timestamp::Duration::hours(1))
            .unwrap(),
    };
    account.save(&harness.db).await.unwrap();

    let response = harness
        .client
        .post(format!("/auth/account/verify/move-{}", user.id))
        .header(ContentType::JSON)
        .dispatch()
        .await;
    assert_eq!(response.status(), Status::Ok);

    assert_eq!(
        events_for(&listener, &user.id, 1).await,
        vec![(
            "account.email_changed".to_string(),
            AccountEvent::EmailChanged {
                user_id: user.id.clone(),
                email: "moved@stoat.chat".into()
            }
        )]
    );
}
