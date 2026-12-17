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
/// write sends the user an `EntitlementsUpdate` event.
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

    let stored = db
        .set_user_entitlement(user_id, &entitlement)
        .await
        .map_err(|error| match error.error_type {
            ErrorType::NotFound => create_error!(UnknownUser),
            _ => error,
        })?;

    if stored.revision != entitlement.revision {
        info!(
            "Ignored stale {} entitlement for {user_id} (revision {} <= {})",
            key.slug(),
            entitlement.revision,
            stored.revision
        );
    } else {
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
    }

    Ok(Json(stored.into()))
}

#[cfg(test)]
mod test {
    use revolt_database::iso8601_timestamp::{Duration, Timestamp};
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    use revolt_database::events::client::EventV1;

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
        assert!(user.has_entitlement(v0::EntitlementKey::UpcomingSubscription).await);

        let response = harness
            .client
            .put(route(&user.id))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .json(&body(Timestamp::UNIX_EPOCH, 2))
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Ok);
        let user = harness.db.fetch_user(&user.id).await.unwrap();
        assert!(!user.has_entitlement(v0::EntitlementKey::UpcomingSubscription).await);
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
        assert!(!user.has_entitlement(v0::EntitlementKey::UpcomingSubscription).await);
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
        assert_eq!(entitlements[0].key, v0::EntitlementKey::UpcomingSubscription);
        assert_eq!(entitlements[0].revision, 1);
    }
}
