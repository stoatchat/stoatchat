use revolt_database::{
    Database, Entitlement, events::client::EventV1, iso8601_timestamp::Timestamp,
};
use revolt_models::v0;
use revolt_result::{ErrorType, Result, create_error};
use rocket::{State, serde::json::Json};

use crate::util::entitlement_issuer::EntitlementIssuer;

/// # Set Entitlement
///
/// Set an entitlement on a user, replacing any entry with the same key.
///
/// The write only applies if its revision is greater than the stored revision,
/// so retried or out-of-order requests never move an entitlement backwards.
/// Responds with the entitlement stored after the call, which carries a newer
/// revision than the request if the request was stale.
///
/// A time in the past for `expires_at` revokes the entitlement. An applied
/// write sends the user an `EntitlementsUpdate` event, and a `UserUpdate`
/// event if it changes the user's public entitlement badges or visible indicator.
/// Servers where the user has a member indicator get a `ServerMemberUpdate`
/// when they gain or lose the right to show it.
///
/// This is intentionally left out of the OpenAPI docs.
/// It uses the config key api.entitlements.issuers to determine access. This is intended for server to server communication.
#[put("/users/<user_id>/entitlements/<key>", data = "<data>")]
pub async fn set_entitlement(
    db: &State<Database>,
    issuer: EntitlementIssuer,
    user_id: &str,
    key: &str,
    data: Json<v0::DataSetEntitlement>,
) -> Result<Json<v0::Entitlement>> {
    let key = v0::EntitlementKey::from_id(key).ok_or_else(|| create_error!(InvalidOperation))?;
    let data = data.into_inner();

    let entitlement = Entitlement {
        key,
        expires_at: data.expires_at,
        revision: data.revision,
        source: issuer.0,
        since: data.since,
        updated_at: Timestamp::now_utc(),
    };

    let (stored, previous) = db
        .set_user_entitlement(user_id, &entitlement)
        .await
        .map_err(|error| match error.error_type {
            ErrorType::NotFound => create_error!(UnknownUser),
            _ => error,
        })?;

    if let Some(mut previous) = previous {
        let indicator_before = previous.visible_indicator().await;
        let could_use_indicator = previous.can_use_indicator().await;
        let badge_changed = if key.has_badge() {
            let previous_badges = previous.entitlement_badges().await;
            let entitlements = previous.entitlements.get_or_insert_with(Vec::new);
            entitlements.retain(|existing| existing.key != key);
            entitlements.push(stored.clone());
            previous_badges != previous.entitlement_badges().await
        } else {
            false
        };

        let user = db.fetch_user(user_id).await?;
        EventV1::EntitlementsUpdate {
            entitlements: user
                .active_entitlements()
                .await
                .into_iter()
                .map(Into::into)
                .collect(),
        }
        .p(user_id.to_string())
        .await;

        let indicator_after = user.visible_indicator().await;
        let indicator_changed = indicator_before != indicator_after;

        if badge_changed || indicator_changed {
            let clear = if indicator_changed && indicator_after.is_none() {
                vec![v0::FieldsUser::Indicator]
            } else {
                vec![]
            };

            EventV1::UserUpdate {
                id: user_id.to_string(),
                data: v0::PartialUser {
                    indicator: indicator_after.filter(|_| indicator_changed),
                    ..Default::default()
                },
                clear,
                event_id: Some(ulid::Ulid::new().to_string()),
            }
            .p(user_id.to_string())
            .await;
        }

        let can_use_indicator = user.can_use_indicator().await;
        if could_use_indicator != can_use_indicator {
            for member in db.fetch_all_memberships(user_id).await? {
                let Some(indicator) = member.indicator else {
                    continue;
                };

                let (indicator, clear) = if can_use_indicator {
                    (Some(indicator), vec![])
                } else {
                    (None, vec![v0::FieldsMember::Indicator])
                };

                EventV1::ServerMemberUpdate {
                    id: member.id.clone().into(),
                    data: v0::PartialMember {
                        indicator,
                        ..Default::default()
                    },
                    clear,
                }
                .p(member.id.server.clone())
                .await;
            }
        }
    } else {
        info!(
            "Ignored stale {} entitlement for {user_id} (revision {} <= {})",
            key.slug(),
            entitlement.revision,
            stored.revision
        );
    }

    Ok(Json(stored.into()))
}

#[cfg(test)]
mod test {
    use revolt_database::iso8601_timestamp::{Duration, Timestamp};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    use revolt_database::{Entitlement, events::client::EventV1};

    use crate::{
        rocket,
        util::test::{PubSubTestHelper, TestHarness},
    };

    /// Secret configured for the `test` issuer in Revolt.test.toml
    static SECRET: &str = "test-entitlements-secret";

    fn route(user_id: &str) -> String {
        format!(
            "/internal/users/{user_id}/entitlements/{}",
            v0::EntitlementKey::UpcomingSubscription.id()
        )
    }

    fn body(expires_at: Timestamp, revision: i64) -> v0::DataSetEntitlement {
        v0::DataSetEntitlement {
            expires_at,
            revision,
            since: in_days(-100),
        }
    }

    fn in_days(days: i64) -> Timestamp {
        Timestamp::now_utc()
            .checked_add(Duration::days(days))
            .unwrap()
    }

    #[rocket::async_test]
    async fn streak_start_is_stored_and_required() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let since = in_days(-400);

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&v0::DataSetEntitlement {
                since,
                ..body(in_days(30), 1)
            })
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let entitlement: v0::Entitlement = response.into_json().await.unwrap();
        // JSON carries millisecond precision
        let millis = |timestamp: Timestamp| {
            timestamp
                .duration_since(Timestamp::UNIX_EPOCH)
                .whole_milliseconds()
        };
        assert_eq!(millis(entitlement.since), millis(since));

        let stored = harness.db.fetch_user(&user.id).await.unwrap();
        assert_eq!(millis(stored.entitlements.unwrap()[0].since), millis(since));

        // Every write has to say when the streak started
        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .header(ContentType::JSON)
            .body(r#"{"expires_at":"2030-01-01T00:00:00Z","revision":2}"#)
            .dispatch()
            .await;
        assert!(response.status().class().is_client_error());
    }

    #[rocket::async_test]
    async fn set_and_revoke_entitlement() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Ok);
        let entitlement: v0::Entitlement = response.into_json().await.unwrap();
        assert_eq!(entitlement.revision, 1);
        assert_eq!(entitlement.source, "test");

        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(
            user.has_entitlement(v0::EntitlementKey::UpcomingSubscription)
                .await
        );

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(Timestamp::UNIX_EPOCH, 2))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Ok);
        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(
            !user
                .has_entitlement(v0::EntitlementKey::UpcomingSubscription)
                .await
        );
        assert_eq!(user.entitlements.unwrap().len(), 1);
    }

    #[rocket::async_test]
    async fn entitlement_overrides_limits() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let base = user.limits().await;

        harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;

        // Revolt.test.toml sets message_length = 4321 for UpcomingSubscription
        let user = harness.db.fetch_user(&user.id).await.unwrap();
        let limits = user.limits().await;
        assert_eq!(limits.message_length, 4321);
        assert_eq!(limits.bots, base.bots);
        assert_eq!(limits.file_upload_size_limit, base.file_upload_size_limit);

        harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(Timestamp::UNIX_EPOCH, 2))
            .dispatch()
            .await;

        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert_eq!(user.limits().await.message_length, base.message_length);
    }

    #[rocket::async_test]
    async fn stale_revision_is_ignored() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;

        for (expires_at, revision) in [(Timestamp::UNIX_EPOCH, 5), (in_days(30), 4)] {
            harness
                .client
                .put(route(&user.id))
                .header(Header::new("Authorization", format!("Bearer {SECRET}")))
                .json(&body(expires_at, revision))
                .dispatch()
                .await;
        }

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 5))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Ok);
        let entitlement: v0::Entitlement = response.into_json().await.unwrap();
        assert_eq!(entitlement.revision, 5);
        assert_eq!(entitlement.expires_at, Timestamp::UNIX_EPOCH);

        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(
            !user
                .has_entitlement(v0::EntitlementKey::UpcomingSubscription)
                .await
        );
    }

    #[rocket::async_test]
    async fn requires_valid_secret() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;

        let missing = harness
            .client
            .put(route(&user.id))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(missing.status(), Status::Unauthorized);

        let wrong = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", "Bearer wrong-secret"))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(wrong.status(), Status::Unauthorized);

        let session_token = harness
            .client
            .put(route(&user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(session_token.status(), Status::Unauthorized);

        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(user.entitlements.is_none());
    }

    #[rocket::async_test]
    async fn rejects_unknown_key_and_user() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;

        let unknown_key = harness
            .client
            .put(format!(
                "/internal/users/{}/entitlements/01AAAAAAAAAAAAAAAAAAAAAAAA",
                user.id
            ))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .header(ContentType::JSON)
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(unknown_key.status(), Status::BadRequest);

        let unknown_user = harness
            .client
            .put(route("01AAAAAAAAAAAAAAAAAAAAAAAA"))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(unknown_user.status(), Status::NotFound);
        let error: serde_json::Value = unknown_user.into_json().await.unwrap();
        assert_eq!(error["type"], "UnknownUser");
    }

    #[rocket::async_test]
    async fn applied_write_notifies_the_user() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let mut events = PubSubTestHelper::new(&format!("{}!", user.id)).await;

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let event = events
            .wait_for_event(|event| matches!(event, EventV1::EntitlementsUpdate { .. }))
            .await;
        let EventV1::EntitlementsUpdate { entitlements } = event else {
            unreachable!()
        };
        assert_eq!(entitlements.len(), 1);
        assert_eq!(
            entitlements[0].key,
            v0::EntitlementKey::UpcomingSubscription
        );
        assert_eq!(entitlements[0].revision, 1);
    }

    #[rocket::async_test]
    async fn entitlement_writes_return_their_own_previous_state() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let mut entitlement = Entitlement {
            key: v0::EntitlementKey::UpcomingSubscription,
            expires_at: in_days(30),
            revision: 1,
            source: "test".into(),
            since: in_days(-100),
            updated_at: Timestamp::now_utc(),
        };
        harness
            .db
            .set_user_entitlement(&user.id, &entitlement)
            .await
            .unwrap();

        entitlement.expires_at = Timestamp::UNIX_EPOCH;
        entitlement.revision = 2;
        let (_, before_revoke) = harness
            .db
            .set_user_entitlement(&user.id, &entitlement)
            .await
            .unwrap();

        entitlement.expires_at = in_days(60);
        entitlement.revision = 3;
        let (_, before_renewal) = harness
            .db
            .set_user_entitlement(&user.id, &entitlement)
            .await
            .unwrap();

        // Read both snapshots after the renewal has already restored the badge.
        assert_eq!(before_revoke.unwrap().entitlement_badges().await.len(), 1);
        assert!(
            before_renewal
                .unwrap()
                .entitlement_badges()
                .await
                .is_empty()
        );
        let (stored, previous) = harness
            .db
            .set_user_entitlement(&user.id, &entitlement)
            .await
            .unwrap();
        assert_eq!(stored.revision, 3);
        assert!(previous.is_none());
    }

    #[rocket::async_test]
    async fn badge_change_emits_user_update() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let since = in_days(-100);

        // Granting UpcomingSubscription emits UserUpdate on the public user topic
        let mut user_events = PubSubTestHelper::new(&user.id).await;
        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&v0::DataSetEntitlement {
                expires_at: in_days(30),
                revision: 1,
                since,
            })
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let event = user_events
            .wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id),
            )
            .await;
        assert!(matches!(
            event,
            EventV1::UserUpdate {
                ref id,
                ref clear,
                ..
            } if id == &user.id && clear.is_empty()
        ));

        // Renewing with the same `since` does not change badges, so no UserUpdate is emitted
        let mut renewal_events = PubSubTestHelper::new(&user.id).await;
        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&v0::DataSetEntitlement {
                expires_at: in_days(60),
                revision: 2,
                since,
            })
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let renewal = rocket::tokio::time::timeout(
            std::time::Duration::from_millis(150),
            renewal_events.wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id),
            ),
        )
        .await;
        assert!(renewal.is_err());

        // Revoking UpcomingSubscription removes the badge and emits UserUpdate
        let mut revoke_events = PubSubTestHelper::new(&user.id).await;
        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&v0::DataSetEntitlement {
                expires_at: Timestamp::UNIX_EPOCH,
                revision: 3,
                since,
            })
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        revoke_events
            .wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id),
            )
            .await;
    }

    #[rocket::async_test]
    async fn non_badge_entitlement_and_bots_do_not_emit_user_update() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (_, bot_user) = harness.new_bot(&user).await;

        let mut user_events = PubSubTestHelper::new(&user.id).await;
        let response = harness
            .client
            .put(format!(
                "/internal/users/{}/entitlements/{}",
                user.id,
                v0::EntitlementKey::StoatStaff.id()
            ))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let staff_event = rocket::tokio::time::timeout(
            std::time::Duration::from_millis(150),
            user_events.wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id),
            ),
        )
        .await;
        assert!(staff_event.is_err());

        let mut bot_events = PubSubTestHelper::new(&bot_user.id).await;
        let response = harness
            .client
            .put(route(&bot_user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let bot_event = rocket::tokio::time::timeout(
            std::time::Duration::from_millis(150),
            bot_events.wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &bot_user.id),
            ),
        )
        .await;
        assert!(bot_event.is_err());
    }

    #[rocket::async_test]
    async fn indicator_change_emits_user_update() {
        let harness = TestHarness::new().await;
        let (_, _, mut user) = harness.new_user().await;
        user.update(
            &harness.db,
            revolt_database::PartialUser {
                indicator: Some(v0::UserIndicator::Fiddling),
                ..Default::default()
            },
            vec![],
        )
        .await
        .unwrap();

        let put = |expires_at, revision| {
            harness
                .client
                .put(route(&user.id))
                .header(Header::new("Authorization", format!("Bearer {SECRET}")))
                .json(&body(expires_at, revision))
        };
        let is_update = |event: &EventV1| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id);

        // Grant reveals the stored indicator
        let mut events = PubSubTestHelper::new(&user.id).await;
        assert_eq!(put(in_days(30), 1).dispatch().await.status(), Status::Ok);
        let EventV1::UserUpdate { data, clear, .. } = events.wait_for_event(is_update).await else {
            unreachable!()
        };
        assert_eq!(data.indicator, Some(v0::UserIndicator::Fiddling));
        assert!(clear.is_empty());

        // Revoke clears it
        let mut events = PubSubTestHelper::new(&user.id).await;
        assert_eq!(put(Timestamp::UNIX_EPOCH, 2).dispatch().await.status(), Status::Ok);
        let EventV1::UserUpdate { data, clear, .. } = events.wait_for_event(is_update).await else {
            unreachable!()
        };
        assert_eq!(data.indicator, None);
        assert_eq!(clear, vec![v0::FieldsUser::Indicator]);
    }

    #[rocket::async_test]
    async fn grant_without_indicator_does_not_set_one() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;

        let mut events = PubSubTestHelper::new(&user.id).await;
        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(in_days(30), 1))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);

        let EventV1::UserUpdate { data, clear, .. } = events
            .wait_for_event(
                |event| matches!(event, EventV1::UserUpdate { id, .. } if id == &user.id),
            )
            .await
        else {
            unreachable!()
        };
        assert_eq!(data.indicator, None);
        assert!(clear.is_empty());
    }
}
