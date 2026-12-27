use revolt_database::{Channel, Database, RelationshipStatus, User, UserFlagsValue};
use revolt_models::v0;
use revolt_result::{Result, create_error};

use rocket::State;
use rocket::serde::json::Json;
use validator::Validate;

/// # Create Group
///
/// Create a new group channel.
#[openapi(tag = "Groups")]
#[post("/create", data = "<data>")]
pub async fn create_group(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataCreateGroup>,
) -> Result<Json<v0::Channel>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let flags = UserFlagsValue(user.flags.unwrap_or(0));
    if flags.has(v0::UserFlags::RestrictedCreateServer) {
        return Err(create_error!(AccountRestricted {
            restriction: "Create Server".to_string()
        }));
    }

    let data = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    for target in &data.users {
        match user.relationship_with(target) {
            RelationshipStatus::Friend | RelationshipStatus::User => {}
            _ => {
                return Err(create_error!(NotFriends));
            }
        }
    }

    Ok(Json(Channel::create_group(db, data, user.id).await?.into()))
}

#[cfg(test)]
mod test {
    use crate::util::test::PubSubTestHelper;
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::events::client::EventV1;
    use revolt_models::v0;
    use rocket::http::{ContentType, Header, Status};

    #[rocket::async_test]
    async fn create_group() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let mut pubsub = PubSubTestHelper::new(&format!("{}!", user.id)).await;

        let response = harness
            .client
            .post("/channels/create")
            .header(Header::new("x-session-token", session.token.to_string()))
            .header(ContentType::JSON)
            .body(
                json!(v0::DataCreateBot {
                    name: TestHarness::rand_string(),
                })
                .to_string(),
            )
            .dispatch()
            .await;

        assert_eq!(response.status(), Status::Ok);

        let channel: v0::Channel = response.into_json().await.expect("`Channel`");
        match channel {
            v0::Channel::Group {
                id,
                owner,
                recipients,
                ..
            } => {
                assert_eq!(owner, user.id);
                assert_eq!(recipients.len(), 1);
                assert!(harness.db.fetch_channel(&id).await.is_ok());

                let event = pubsub
                    .wait_for_event(|event| match event {
                        EventV1::ChannelCreate(channel) => channel.id() == id,
                        _ => false,
                    })
                    .await;

                match event {
                    EventV1::ChannelCreate(v0::Channel::Group {
                        owner: channel_owner,
                        ..
                    }) => {
                        assert_eq!(owner, channel_owner);
                    }
                    _ => unreachable!(),
                }
            }
            _ => unreachable!(),
        }
    }

    #[rocket::async_test]
    async fn restricted_create_group() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;

        harness
            .restrict_user(&mut user, &[v0::UserFlags::RestrictedCreateServer])
            .await;

        let response = harness
            .post_json(&session, "/channels/create".into(), json!({ "name": "no" }))
            .await;
        TestHarness::assert_restricted(response, "Create Server").await;
    }
}
