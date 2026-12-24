use revolt_config::config;
use revolt_database::{Database, Member, Server, User, UserFlagsValue};
use revolt_models::v0;
use revolt_result::{Result, create_error};

use rocket::State;
use rocket::serde::json::Json;
use validator::Validate;

/// # Create Server
///
/// Create a new server.
#[openapi(tag = "Server Information")]
#[post("/create", data = "<data>")]
pub async fn create_server(
    db: &State<Database>,
    user: User,
    data: Json<v0::DataCreateServer>,
) -> Result<Json<v0::CreateServerLegacyResponse>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    let flags = UserFlagsValue(user.flags.unwrap_or(0));
    if flags.has(v0::UserFlags::RestrictedCreateServer) {
        return Err(create_error!(AccountRestricted {
            restriction: "Create Server".to_string()
        }));
    }

    let config = config().await;

    if !config
        .features
        .limits
        .global
        .restrict_server_creation
        .is_empty()
        && !config
            .features
            .limits
            .global
            .restrict_server_creation
            .contains(&user.id)
    {
        return Err(create_error!(CantCreateServers));
    }

    let data = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    user.can_acquire_server(db).await?;

    let (server, channels) = Server::create(db, data, &user, true).await?;
    let (_, channels) = Member::create(db, &server, &user, Some(channels)).await?;

    Ok(Json(v0::CreateServerLegacyResponse {
        server: server.into(db).await,
        channels: channels.into_iter().map(|channel| channel.into()).collect(),
    }))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_models::v0;
    use rocket::http::Status;

    #[rocket::async_test]
    async fn restricted_create_server() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;

        let response = harness
            .post_json(&session, "/servers/create".into(), json!({ "name": "ok" }))
            .await;
        assert_eq!(
            response.status(),
            Status::Ok,
            "control: unrestricted server create"
        );

        harness
            .restrict_user(&mut user, &[v0::UserFlags::RestrictedCreateServer])
            .await;

        let response = harness
            .post_json(&session, "/servers/create".into(), json!({ "name": "no" }))
            .await;
        TestHarness::assert_restricted(response, "Create Server").await;
    }
}
