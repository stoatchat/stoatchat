use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_user_permissions, UserPermission};
use revolt_result::Result;
use rocket::{serde::json::Json, State};

/// # Fetch User Profile
///
/// Retrieve a user's profile data.
///
/// Will fail if you do not have permission to access the other user's profile.
#[openapi(tag = "User Information")]
#[get("/<target>/profile")]
pub async fn profile(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::UserProfile>> {
    if user.id == target.id {
        return Ok(Json(user.into_profile().await));
    }

    let target = target.as_user(db).await?;

    let mut query = DatabasePermissionQuery::new(db, &user).user(&target);
    calculate_user_permissions(&mut query)
        .await
        .throw_if_lacking_user_permission(UserPermission::ViewProfile)?;

    Ok(Json(target.into_profile().await))
}

#[cfg(test)]
mod test {
    use revolt_database::{
        Entitlement, Member,
        iso8601_timestamp::{Duration, Timestamp},
    };
    use revolt_models::v0;
    use rocket::http::{Header, Status};

    use crate::{rocket, util::test::TestHarness};

    fn millis(timestamp: Timestamp) -> i128 {
        timestamp
            .duration_since(Timestamp::UNIX_EPOCH)
            .whole_milliseconds()
    }

    #[rocket::async_test]
    async fn includes_active_subscription_badge_on_profile() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, viewer_session, viewer) = harness.new_user().await;
        let (server, _) = harness.new_server(&user).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .unwrap();
        Member::create(&harness.db, &server, &viewer, None)
            .await
            .unwrap();

        // No entitlement -> entitlement_badges is omitted from JSON
        let response = harness
            .client
            .get(format!("/users/{}/profile", user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let raw: serde_json::Value = response.into_json().await.unwrap();
        assert!(raw.get("entitlement_badges").is_none());

        let since = Timestamp::now_utc()
            .checked_sub(Duration::days(45))
            .unwrap();
        let expires_at = Timestamp::now_utc()
            .checked_add(Duration::days(30))
            .unwrap();

        // Grant UpcomingSubscription and StoatStaff
        for (key, revision) in [
            (v0::EntitlementKey::UpcomingSubscription, 1),
            (v0::EntitlementKey::StoatStaff, 1),
        ] {
            harness
                .db
                .set_user_entitlement(
                    &user.id,
                    &Entitlement {
                        key,
                        expires_at,
                        revision,
                        source: "test".to_string(),
                        since,
                        updated_at: Timestamp::now_utc(),
                    },
                )
                .await
                .unwrap();
        }

        // Visible on own profile and to other users who can view the profile
        for token in [&session.token, &viewer_session.token] {
            let response = harness
                .client
                .get(format!("/users/{}/profile", user.id))
                .header(Header::new("x-session-token", token.to_string()))
                .dispatch()
                .await;
            assert_eq!(response.status(), Status::Ok);
            let profile: v0::UserProfile = response.into_json().await.unwrap();
            assert_eq!(profile.entitlement_badges.len(), 1);
            assert_eq!(
                profile.entitlement_badges[0].key,
                v0::EntitlementKey::UpcomingSubscription
            );
            assert_eq!(millis(profile.entitlement_badges[0].since), millis(since));
        }

        // Revoked -> no longer shown
        harness
            .db
            .set_user_entitlement(
                &user.id,
                &Entitlement {
                    key: v0::EntitlementKey::UpcomingSubscription,
                    expires_at: Timestamp::UNIX_EPOCH,
                    revision: 2,
                    source: "test".to_string(),
                    since,
                    updated_at: Timestamp::now_utc(),
                },
            )
            .await
            .unwrap();

        let response = harness
            .client
            .get(format!("/users/{}/profile", user.id))
            .header(Header::new(
                "x-session-token",
                viewer_session.token.to_string(),
            ))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let profile: v0::UserProfile = response.into_json().await.unwrap();
        assert!(profile.entitlement_badges.is_empty());
    }

    #[rocket::async_test]
    async fn bot_profile_does_not_include_subscription_badge() {
        let harness = TestHarness::new().await;
        let (_, session, owner) = harness.new_user().await;
        let (_, bot_user) = harness.new_bot(&owner).await;
        let (server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &owner, None)
            .await
            .unwrap();
        Member::create(&harness.db, &server, &bot_user, None)
            .await
            .unwrap();

        harness
            .db
            .set_user_entitlement(
                &bot_user.id,
                &Entitlement {
                    key: v0::EntitlementKey::UpcomingSubscription,
                    expires_at: Timestamp::now_utc()
                        .checked_add(Duration::days(30))
                        .unwrap(),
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
            .get(format!("/users/{}/profile", bot_user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let profile: v0::UserProfile = response.into_json().await.unwrap();
        assert!(profile.entitlement_badges.is_empty());
    }
}
