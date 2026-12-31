use revolt_database::FieldsUser;
use revolt_database::{Database, File, PartialUser, User, util::reference::Reference};
use revolt_models::v0::{self, EntitlementKey};
use revolt_result::{Result, create_error};
use rocket::State;
use rocket::serde::json::Json;
use validator::Validate;

/// # Edit User
///
/// Edit currently authenticated user.
#[openapi(tag = "User Information")]
#[patch("/<target>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    mut user: User,
    target: Reference<'_>,
    data: Json<v0::DataEditUser>,
) -> Result<Json<v0::User>> {
    let data: v0::DataEditUser = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    // Filter out invalid edit fields
    if !user.privileged && (data.badges.is_some() || data.flags.is_some()) {
        return Err(create_error!(NotPrivileged));
    }

    // If we want to edit a different user than self, ensure we have
    // permissions and subsequently replace the user in question
    if target.id != "@me" && target.id != user.id {
        let target_user = target.as_user(db).await?;
        let is_bot_owner = target_user
            .bot
            .as_ref()
            .map(|bot| bot.owner == user.id)
            .unwrap_or_default();

        if !is_bot_owner && !user.privileged {
            return Err(create_error!(NotPrivileged));
        }

        user = target_user;
    }

    // Bots always have indicators
    if data.indicator.is_some()
        && user.bot.is_none()
        && !user
            .has_entitlement(EntitlementKey::UpcomingSubscription)
            .await
    {
        return Err(create_error!(MissingEntitlement {
            entitlement: EntitlementKey::UpcomingSubscription.id().to_string()
        }));
    }

    // Exit out early if nothing is changed
    if data.display_name.is_none()
        && data.pronouns.is_none()
        && data.status.is_none()
        && data.profile.is_none()
        && data.avatar.is_none()
        && data.badges.is_none()
        && data.flags.is_none()
        && data.indicator.is_none()
        && data.remove.is_empty()
    {
        return Ok(Json(user.into_self(false).await));
    }

    // 1. Remove fields from object
    if data.remove.contains(&v0::FieldsUser::Avatar) {
        if let Some(avatar) = &user.avatar {
            db.mark_attachment_as_deleted(&avatar.id).await?;
        }
    }

    if data.remove.contains(&v0::FieldsUser::ProfileBackground) {
        if let Some(profile) = &user.profile {
            if let Some(background) = &profile.background {
                db.mark_attachment_as_deleted(&background.id).await?;
            }
        }
    }

    for field in &data.remove {
        let field: FieldsUser = field.clone().into();
        user.remove_field(&field);
    }

    let mut partial: PartialUser = PartialUser {
        display_name: data.display_name,
        pronouns: data.pronouns,
        badges: data.badges,
        flags: data.flags,
        indicator: data.indicator,
        ..Default::default()
    };

    // 2. Apply new avatar
    if let Some(avatar) = data.avatar {
        partial.avatar = Some(File::use_user_avatar(db, &avatar, &user.id, &user.id).await?);
    }

    // 3. Apply new status
    if let Some(status) = data.status {
        let mut new_status = user.status.take().unwrap_or_default();
        if let Some(text) = status.text {
            new_status.text = Some(text);
        }

        if let Some(presence) = status.presence {
            new_status.presence = Some(presence.into());
        }

        partial.status = Some(new_status);
    }

    // 4. Apply new profile
    if let Some(profile) = data.profile {
        let mut new_profile = user.profile.take().unwrap_or_default();
        if let Some(content) = profile.content {
            new_profile.content = Some(content);
        }

        if let Some(background) = profile.background {
            new_profile.background =
                Some(File::use_background(db, &background, &user.id, &user.id).await?);
        }

        partial.profile = Some(new_profile);
    }

    user.update(
        db,
        partial,
        data.remove.into_iter().map(Into::into).collect(),
    )
    .await?;

    Ok(Json(user.into_self(false).await))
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

    async fn grant(harness: &TestHarness, user_id: &str, expires_at: Timestamp, revision: i64) {
        harness
            .db
            .set_user_entitlement(
                user_id,
                &Entitlement {
                    key: v0::EntitlementKey::UpcomingSubscription,
                    expires_at,
                    revision,
                    source: "test".to_string(),
                    since: Timestamp::now_utc(),
                    updated_at: Timestamp::now_utc(),
                },
            )
            .await
            .unwrap();
    }

    #[rocket::async_test]
    async fn indicator_requires_entitlement_and_hides_when_lost() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let token = Header::new("x-session-token", session.token.to_string());

        let response = harness
            .client
            .patch("/users/@me")
            .header(token.clone())
            .json(&serde_json::json!({ "indicator": 1 }))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::PaymentRequired);
        drop(response);

        let future = Timestamp::now_utc().checked_add(Duration::days(30)).unwrap();
        grant(&harness, &user.id, future, 1).await;

        let response = harness
            .client
            .patch("/users/@me")
            .header(token.clone())
            .json(&serde_json::json!({ "indicator": 1 }))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let edited: v0::User = response.into_json().await.unwrap();
        assert_eq!(edited.indicator, Some(v0::UserIndicator::Placeholder1));

        grant(&harness, &user.id, Timestamp::UNIX_EPOCH, 2).await;

        let response = harness
            .client
            .get(format!("/users/{}", user.id))
            .header(token.clone())
            .dispatch()
            .await;
        let fetched: v0::User = response.into_json().await.unwrap();
        assert_eq!(fetched.indicator, None);

        // Stored value comes back when re-granted
        grant(&harness, &user.id, future, 3).await;

        let response = harness
            .client
            .get("/users/@me")
            .header(token)
            .dispatch()
            .await;
        let fetched: v0::User = response.into_json().await.unwrap();
        assert_eq!(fetched.indicator, Some(v0::UserIndicator::Placeholder1));
    }

    #[rocket::async_test]
    async fn bots_always_have_indicator() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, bot_user) = harness.new_bot(&user).await;

        let response = harness
            .client
            .patch(format!("/users/{}", bot_user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .json(&serde_json::json!({ "indicator": 1 }))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let edited: v0::User = response.into_json().await.unwrap();
        assert_eq!(edited.indicator, Some(v0::UserIndicator::Placeholder1));
    }
}
