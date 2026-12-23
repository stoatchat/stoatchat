use revolt_database::User;
use revolt_models::v0;
use revolt_result::Result;
use rocket::serde::json::Json;

/// # Fetch Entitlements
///
/// Retrieve the entitlements you currently hold, such as an active premium
/// subscription.
///
/// Entitlements stop applying at `expires_at`. New entitlements will be in
/// `EntitlementsUpdate` events; however, an entitlement that simply runs out
/// does not send an event event, so you should compare `expires_at` against
/// the current time.
#[openapi(tag = "User Information")]
#[get("/@me/entitlements")]
pub async fn fetch_entitlements(user: User) -> Result<Json<Vec<v0::Entitlement>>> {
    Ok(Json(
        user.active_entitlements()
            .await
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[cfg(test)]
mod test {
    use revolt_database::{
        Entitlement,
        iso8601_timestamp::{Duration, Timestamp},
    };
    use revolt_models::v0;
    use rocket::http::{Header, Status};

    use crate::{rocket, util::test::TestHarness};

    #[rocket::async_test]
    async fn lists_only_active_entitlements() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;

        let response = harness
            .client
            .get("/users/@me/entitlements")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let entitlements: Vec<v0::Entitlement> = response.into_json().await.unwrap();
        assert!(entitlements.is_empty());

        let expires_at = Timestamp::now_utc()
            .checked_add(Duration::days(30))
            .unwrap();
        harness
            .db
            .set_user_entitlement(
                &user.id,
                &Entitlement {
                    key: v0::EntitlementKey::UpcomingSubscription,
                    expires_at,
                    revision: 1,
                    source: "test".to_string(),
                    since: Timestamp::now_utc(),
                    updated_at: Timestamp::now_utc(),
                },
            )
            .await
            .unwrap();

        let response = harness
            .client
            .get("/users/@me/entitlements")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let entitlements: Vec<v0::Entitlement> = response.into_json().await.unwrap();
        assert_eq!(entitlements.len(), 1);
        assert_eq!(entitlements[0].key, v0::EntitlementKey::UpcomingSubscription);
        // JSON carries millisecond precision
        let millis = |timestamp: Timestamp| {
            timestamp
                .duration_since(Timestamp::UNIX_EPOCH)
                .whole_milliseconds()
        };
        assert_eq!(millis(entitlements[0].expires_at), millis(expires_at));

        // Revoked: still stored, but no longer listed
        harness
            .db
            .set_user_entitlement(
                &user.id,
                &Entitlement {
                    key: v0::EntitlementKey::UpcomingSubscription,
                    expires_at: Timestamp::UNIX_EPOCH,
                    revision: 2,
                    source: "test".to_string(),
                    since: Timestamp::now_utc(),
                    updated_at: Timestamp::now_utc(),
                },
            )
            .await
            .unwrap();

        let response = harness
            .client
            .get("/users/@me/entitlements")
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        let entitlements: Vec<v0::Entitlement> = response.into_json().await.unwrap();
        assert!(entitlements.is_empty());
    }

    #[rocket::async_test]
    async fn requires_a_session() {
        let harness = TestHarness::new().await;
        let response = harness
            .client
            .get("/users/@me/entitlements")
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Unauthorized);
    }
}
