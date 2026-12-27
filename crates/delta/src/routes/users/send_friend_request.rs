// use revolt_database::util::reference::Reference;
use revolt_database::{AMQP, Database, User, UserFlagsValue};
use revolt_models::v0;
use revolt_result::{Result, create_error};
use rocket::State;
use rocket::serde::json::Json;

/// # Send Friend Request
///
/// Send a friend request to another user.
#[openapi(tag = "Relationships")]
#[post("/friend", data = "<data>")]
pub async fn send_friend_request(
    db: &State<Database>,
    amqp: &State<AMQP>,
    mut user: User,
    data: Json<v0::DataSendFriendRequest>,
) -> Result<Json<v0::User>> {
    let flags = UserFlagsValue(user.flags.unwrap_or(0));

    if flags.has(v0::UserFlags::RestrictedSendFriendRequests) {
        return Err(create_error!(AccountRestricted {
            restriction: "Send Friend Requests".to_string()
        }));
    }

    if let Some((username, discriminator)) = data.username.split_once('#') {
        let mut target = db.fetch_user_by_username(username, discriminator).await?;

        if user.bot.is_some() || target.bot.is_some() {
            return Err(create_error!(IsBot));
        }

        user.add_friend(db, amqp, &mut target).await?;
        Ok(Json(target.into(db, &user).await))
    } else {
        Err(create_error!(InvalidProperty))
    }
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::User;
    use revolt_models::v0;
    use rocket::http::Status;

    fn username(user: &User) -> String {
        format!("{}#{}", user.username, user.discriminator)
    }

    #[rocket::async_test]
    async fn restricted_send_friend_requests() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, _, target_a) = harness.new_user().await;
        let (_, _, target_b) = harness.new_user().await;

        let response = harness
            .post_json(
                &session,
                "/users/friend".into(),
                json!({ "username": username(&target_a) }),
            )
            .await;
        assert_eq!(
            response.status(),
            Status::Ok,
            "control: unrestricted friend request"
        );

        harness
            .restrict_user(&mut user, &[v0::UserFlags::RestrictedSendFriendRequests])
            .await;

        let response = harness
            .post_json(
                &session,
                "/users/friend".into(),
                json!({ "username": username(&target_b) }),
            )
            .await;
        TestHarness::assert_restricted(response, "Send Friend Requests").await;
    }

    /// Unrelated restrictions must not block sending a friend request
    #[rocket::async_test]
    async fn friend_request_with_unrelated_restrictions() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, _, target) = harness.new_user().await;

        harness
            .restrict_user(
                &mut user,
                &[
                    v0::UserFlags::RestrictedSendMessages,
                    v0::UserFlags::RestrictedSendAttachments,
                    v0::UserFlags::RestrictedJoinVoice,
                    v0::UserFlags::RestrictedCreateServer,
                ],
            )
            .await;

        let response = harness
            .post_json(
                &session,
                "/users/friend".into(),
                json!({ "username": username(&target) }),
            )
            .await;
        assert_eq!(response.status(), Status::Ok);
    }
}
