use std::time::Duration;

use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    AuditLogEntryAction, Database, Message, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

/// # Bulk Delete Messages
///
/// Delete multiple messages you've sent or one you have permission to delete.
///
/// This will always require `ManageMessages` permission regardless of whether you own the message or not.
///
/// Messages must have been sent within the past 1 week.
#[openapi(tag = "Messaging")]
#[delete("/<target>/messages/bulk", data = "<options>", rank = 1)]
pub async fn bulk_delete_messages(
    db: &State<Database>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    options: Json<v0::OptionsBulkDelete>,
) -> Result<EmptyResponse> {
    let options = options.into_inner();
    options.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    for id in &options.ids {
        if ulid::Ulid::from_string(id)
            .map_err(|_| create_error!(InvalidOperation))?
            .datetime()
            .elapsed()
            .expect("Time went backwards")
            > Duration::from_hours(7 * 24)  // 7 days
        {
            return Err(create_error!(InvalidOperation));
        }
    }

    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    calculate_channel_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageMessages)?;

    Message::bulk_delete(db, target.id, options.ids.clone()).await?;

    if let Some(server) = channel.server() {
        AuditLogEntryAction::MessageBulkDelete {
            channel: channel.id().to_string(),
            count: options.ids.len(),
        }
        .insert(db, server.to_string(), reason, user.id, None)
        .await;
    };

    Ok(EmptyResponse)
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use rocket::http::{ContentType, Header, Status};
    use serde_json::json;

    #[rocket::async_test]
    async fn bulk_deleting_messages_removes_their_mentions() {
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
            .delete(format!("/channels/{}/messages/bulk", message.channel))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(json!({ "ids": [message.id] }).to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::NoContent);

        let unread = harness
            .db
            .fetch_unread(&mentioned.id, &message.channel)
            .await
            .expect("Failed to fetch unread")
            .expect("`ChannelUnread`");
        assert_eq!(unread.mentions, Some(vec![other_id]));
    }
}
