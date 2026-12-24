use revolt_database::{Database, DeletionInfo, EmailVerification};
use revolt_models::v0;
use revolt_result::{ErrorType, Result, create_error};
use rocket::{State, serde::json::Json};

use crate::util::entitlement_issuer::EntitlementIssuer;

/// # Fetch Account
///
/// Fetch account details for M2M entitlements issuer use cases.
/// Pairs with the account events published to
/// `api.entitlements.account_events_exchange` (Revolt.toml)
/// for when an event was missed or a consumer starts fresh.
#[get("/users/<user_id>/account")]
pub async fn fetch_account(
    db: &State<Database>,
    _issuer: EntitlementIssuer,
    user_id: &str,
) -> Result<Json<v0::InternalAccount>> {
    let account = db
        .fetch_account(user_id)
        .await
        .map_err(|error| match error.error_type {
            ErrorType::NotFound => create_error!(UnknownUser),
            _ => error,
        })?;

    let deleted = matches!(account.deletion, Some(DeletionInfo::Deleted));
    let deletion_scheduled_after = match account.deletion {
        Some(DeletionInfo::Scheduled { after }) => Some(after),
        _ => None,
    };

    Ok(Json(v0::InternalAccount {
        id: account.id,
        email: (!deleted).then_some(account.email),
        // Moving keeps the old address until the new one is verified
        email_verified: !deleted
            && matches!(
                account.verification,
                EmailVerification::Verified | EmailVerification::Moving { .. }
            ),
        disabled: account.disabled,
        deletion_scheduled_after,
        deleted,
    }))
}

#[cfg(test)]
mod test {
    use revolt_database::EmailVerification;
    use revolt_models::v0;
    use rocket::http::{Header, Status};

    use crate::{rocket, util::test::TestHarness};

    /// Secret configured for the `test` issuer in Revolt.test.toml
    static SECRET: &str = "test-entitlements-secret";

    async fn fetch(harness: &TestHarness, user_id: &str) -> (Status, Option<v0::InternalAccount>) {
        let response = harness
            .client
            .get(format!("/internal/users/{user_id}/account"))
            .header(Header::new("Authorization", format!("Bearer {SECRET}")))
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_json().await)
    }

    #[rocket::async_test]
    async fn returns_account_details() {
        let harness = TestHarness::new().await;
        let (account, _, user) = harness.new_user().await;

        let (status, body) = fetch(&harness, &user.id).await;
        assert_eq!(status, Status::Ok);
        assert_eq!(
            body.unwrap(),
            v0::InternalAccount {
                id: user.id.clone(),
                email: Some(account.email.clone()),
                email_verified: true,
                disabled: false,
                deletion_scheduled_after: None,
                deleted: false,
            }
        );
    }

    #[rocket::async_test]
    async fn reflects_lifecycle_changes() {
        let harness = TestHarness::new().await;
        let (mut account, _, user) = harness.new_user().await;

        account.schedule_deletion(&harness.db).await.unwrap();
        let body = fetch(&harness, &user.id).await.1.unwrap();
        assert!(body.disabled);
        assert!(body.deletion_scheduled_after.is_some());
        assert!(!body.deleted);

        account.mark_deleted(&harness.db).await.unwrap();
        let body = fetch(&harness, &user.id).await.1.unwrap();
        assert!(body.deleted);
        assert_eq!(body.email, None);
        assert!(!body.email_verified);
    }

    #[rocket::async_test]
    async fn unverified_email_is_reported() {
        let harness = TestHarness::new().await;
        let (mut account, _, user) = harness.new_user().await;
        account.verification = EmailVerification::Pending {
            token: "token".into(),
            expiry: revolt_database::iso8601_timestamp::Timestamp::now_utc(),
        };
        account.save(&harness.db).await.unwrap();

        let body = fetch(&harness, &user.id).await.1.unwrap();
        assert!(!body.email_verified);
    }

    #[rocket::async_test]
    async fn requires_issuer_and_known_user() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;

        let response = harness
            .client
            .get(format!("/internal/users/{}/account", user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Unauthorized);

        let (status, _) = fetch(&harness, "01AAAAAAAAAAAAAAAAAAAAAAAA").await;
        assert_eq!(status, Status::NotFound);
    }
}
