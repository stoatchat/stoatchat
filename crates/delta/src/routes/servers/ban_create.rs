use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    voice::{
        get_user_voice_channel_in_server, remove_user_from_voice_channel, UserVoiceChannel,
        VoiceClient,
    },
    AuditLogEntryAction, Database, Message, RemovalIntention, ServerBan, User,
};
use revolt_models::v0;
use std::time::{Duration, SystemTime};

use revolt_database::events::client::EventV1;
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use ulid::Ulid;
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

/// # Ban User
///
/// Ban a user by their id.
#[openapi(tag = "Server Members")]
#[put("/<server>/bans/<target>", data = "<data>")]
pub async fn ban(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    audit_log_reason: AuditLogReason,
    server: Reference<'_>,
    target: Reference<'_>,
    data: Json<v0::DataBanCreate>,
) -> Result<Json<v0::ServerBan>> {
    let data = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    let server = server.as_server(db).await?;

    if target.id == user.id {
        return Err(create_error!(CannotRemoveYourself));
    }

    if target.id == server.owner {
        return Err(create_error!(InvalidOperation));
    }

    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::BanMembers)?;

    // If member exists, check privileges against them
    if let Ok(member) = target.as_member(db, &server.id).await {
        if member.get_ranking(query.server_ref().as_ref().unwrap())
            <= query.get_member_rank().unwrap_or(i64::MIN)
        {
            return Err(create_error!(NotElevated));
        }

        member
            .remove(db, &server, RemovalIntention::Ban, false)
            .await?;

        // If the member is in a voice channel while banned kick them from the voice channel
        if let Some(channel_id) = get_user_voice_channel_in_server(target.id, &server.id).await? {
            remove_user_from_voice_channel(
                voice_client,
                &UserVoiceChannel {
                    id: channel_id,
                    server_id: Some(server.id.clone()),
                },
                target.id,
            )
            .await?;
        }
    }
    // We do this outside the member check so we can sweep hit-and-run spammers who already left.
    if let Some(seconds) = data.delete_message_seconds {
        if seconds > 0 {
            let threshold_time = SystemTime::now() - Duration::from_secs(seconds as u64);

            Message::bulk_delete_by_author_since(db, &server.channels, target.id, threshold_time)
                .await?;
        }
    }

    let ban = ServerBan::create(db, &server, target.id, data.reason.clone()).await?;

    server.cleanup_managed_bot_role(db, target.id).await?;

    AuditLogEntryAction::BanCreate {
        user: target.id.to_string(),
    }
    .insert(
        db,
        server.id,
        audit_log_reason.0.or(data.reason),
        user.id,
        Some(target.id.to_string()),
    )
    .await;

    Ok(Json(ban.into()))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use rocket::http::{ContentType, Header, Status};
    use serde_json::json;

    #[rocket::async_test]
    async fn banning_with_message_deletion_removes_mentions() {
        let harness = TestHarness::new().await;
        let (_, session, owner) = harness.new_user().await;
        let (_, _, author) = harness.new_user().await;
        let (_, _, mentioned) = harness.new_user().await;
        let (server, channels) = harness.new_server(&owner).await;
        let (_, _, message) = harness.new_message(&author, &server, channels).await;

        let other_id = ulid::Ulid::new().to_string();
        harness
            .db
            .add_mention_to_unread(
                &message.channel,
                &mentioned.id,
                &[message.id.clone(), other_id.clone()],
            )
            .await
            .expect("Failed to add mentions");

        let response = harness
            .client
            .put(format!("/servers/{}/bans/{}", server.id, author.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(json!({ "delete_message_seconds": 60 }).to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);

        let unread = harness
            .db
            .fetch_unread(&mentioned.id, &message.channel)
            .await
            .expect("Failed to fetch unread")
            .expect("`ChannelUnread`");
        assert_eq!(unread.mentions, Some(vec![other_id]));
    }
}
