use std::time::Duration;

use redis_kiss::{AsyncCommands, get_connection, redis};
use revolt_database::events::client::EventV1;
use revolt_database::util::permissions::DatabasePermissionQuery;
use revolt_database::{AMQP, Channel, Interactions, Message, UserFlagsValue};
use revolt_database::{
    Database, User, util::idempotency::IdempotencyKey, util::reference::Reference,
};
use revolt_models::v0;
use revolt_models::v0::ChannelSlowmode;
use revolt_permissions::PermissionQuery;
use revolt_permissions::{ChannelPermission, calculate_channel_permissions};
use revolt_result::{Result, create_error};
use rocket::State;
use rocket::serde::json::Json;
use validator::Validate;

/// # Send Message
///
/// Sends a message to the given channel.
#[openapi(tag = "Messaging")]
#[post("/<target>/messages", data = "<data>")]
pub async fn message_send(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataMessageSend>,
    idempotency: IdempotencyKey,
) -> Result<Json<v0::Message>> {
    let flags = UserFlagsValue(user.flags.unwrap_or(0));
    if flags.has(v0::UserFlags::RestrictedSendMessages) {
        return Err(create_error!(AccountRestricted {
            restriction: "Send Messages".to_string()
        }));
    }

    // Ensure we have permissions to send a message
    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessage)?;

    let data = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    // Verify permissions for masquerade
    if let Some(masq) = &data.masquerade {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::Masquerade)?;

        if masq.colour.is_some() {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ManageRole)?;
        }
    }

    // Check permissions for embeds
    if data.embeds.as_ref().is_some_and(|v| !v.is_empty()) {
        if flags.has(v0::UserFlags::RestrictedSendAttachments) {
            return Err(create_error!(AccountRestricted {
                restriction: "Send Embeds".to_string()
            }));
        }
        permissions.throw_if_lacking_channel_permission(ChannelPermission::SendEmbeds)?;
    }

    // Check permissions for files
    if data.attachments.as_ref().is_some_and(|v| !v.is_empty()) {
        if flags.has(v0::UserFlags::RestrictedSendAttachments) {
            return Err(create_error!(AccountRestricted {
                restriction: "Send Files".to_string()
            }));
        }
        permissions.throw_if_lacking_channel_permission(ChannelPermission::UploadFiles)?;
    }

    if !permissions.has_channel_permission(ChannelPermission::BypassSlowmode) {
        if let Channel::TextChannel {
            slowmode: Some(channel_slowmode),
            id: channel_id,
            ..
        } = &channel
        {
            if *channel_slowmode > 0 {
                if let Ok(conn) = get_connection().await {
                    let mut conn = conn.into_inner();

                    let slowmode_key = format!("slowmode:{}:{}", user.id, channel_id);

                    // Atomic check-and-set: only set if absent and apply expiry in one command.
                    let set_result: Option<String> = conn
                        .set_options(
                            &slowmode_key,
                            "1", // The value doesn't matter, only the key's existence
                            redis::SetOptions::default()
                                .conditional_set(redis::ExistenceCheck::NX)
                                .with_expiration(redis::SetExpiry::EX(*channel_slowmode as usize)),
                        )
                        .await
                        .unwrap_or(None);

                    if set_result.is_some() {
                        let idx_key = format!("slowmode_idx:{}", user.id);
                        conn.sadd::<_, _, ()>(&idx_key, channel_id.as_str())
                            .await
                            .ok();
                        conn.expire::<_, ()>(&idx_key, *channel_slowmode as usize)
                            .await
                            .ok();
                    }

                    // If `set_result` is None, the `NX` condition failed because the key already exists.
                    // This means the user is currently in slowmode.
                    if set_result.is_none() {
                        // Fetch the remaining TTL to accurately populate the retry_after field
                        let ttl: i64 = conn.ttl(&slowmode_key).await.unwrap_or(0);

                        // Redis returns positive integers for valid TTLs
                        if ttl > 0 {
                            EventV1::UserSlowmodes {
                                slowmodes: vec![ChannelSlowmode {
                                    channel_id: channel_id.to_string(),
                                    duration: *channel_slowmode,
                                    retry_after: ttl as u64,
                                }],
                            }
                            .p(user.id.clone())
                            .await;
                            return Err(create_error!(InSlowmode {
                                retry_after: ttl as u64
                            }));
                        }
                    } else {
                        EventV1::UserSlowmodes {
                            slowmodes: vec![ChannelSlowmode {
                                channel_id: channel_id.to_string(),
                                duration: *channel_slowmode,
                                retry_after: *channel_slowmode,
                            }],
                        }
                        .p(user.id.clone())
                        .await;
                    }
                }
                // If Redis connection fails, just skip the slowmode check
            }
        }
    }

    // Ensure interactions information is correct
    if let Some(interactions) = &data.interactions {
        let interactions: Interactions = interactions.clone().into();
        interactions.validate(db, &channel, &permissions).await?;
    }

    // Disallow mentions for new users (TRUST-0: <12 hours age) in public servers
    let allow_mentions = if let Some(server) = query.server_ref() {
        if server.discoverable {
            (ulid::Ulid::from_string(&user.id)
                .unwrap()
                .datetime()
                .elapsed()
                .expect("Time went backwards"))
                >= Duration::from_hours(12)
        } else {
            true
        }
    } else {
        true
    };

    // Create the message
    let author: v0::User = user.clone().into(db, Some(&user)).await;

    // Make sure we have server member (edge case if server owner)
    query.are_we_a_member().await;

    // Create model user / members
    let model_user = user
        .clone()
        .into_known_static(revolt_presence::is_online(&user.id).await)
        .await;

    let model_member: Option<v0::Member> = match query.member_ref().as_ref() {
        Some(member) => Some(member.clone().into_owned().into_model(&user).await),
        None => None,
    };

    let auto_ack = data.auto_ack;
    let channel_id = channel.id().to_string();

    let message = Message::create_from_api(
        db,
        amqp,
        channel,
        data,
        v0::MessageAuthor::User(&author),
        Some(model_user.clone()),
        model_member.clone(),
        user.limits().await,
        idempotency,
        permissions.has_channel_permission(ChannelPermission::SendEmbeds)
            && !flags.has(v0::UserFlags::RestrictedSendAttachments),
        allow_mentions,
    )
    .await?;

    if auto_ack {
        _ = amqp
            .ack_notification_message(user.id, channel_id, message.id.clone())
            .await;
    }

    Ok(Json(message.into_model(Some(model_user), model_member)))
}

#[cfg(test)]
mod test {
    use std::collections::HashMap;

    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{
        Channel, File, Member, Message, MessageFlagsValue, Metadata, PartialChannel, PartialMember,
        Role, Server, Session, User,
        util::{idempotency::IdempotencyKey, reference::Reference},
    };
    use revolt_models::v0::{self, DataCreateServerChannel, MessageFlags};
    use revolt_permissions::{ChannelPermission, OverrideField};
    use revolt_result::ErrorType;
    use rocket::http::{ContentType, Header, Status};
    use serde_json::Value;
    use ulid::Ulid;

    #[rocket::async_test]
    async fn message_mention_constraints() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (_, _, second_user) = harness.new_user().await;

        let (server, channels) = Server::create(
            &harness.db,
            v0::DataCreateServer {
                name: "Test Server".to_string(),
                ..Default::default()
            },
            &user,
            true,
        )
        .await
        .expect("Failed to create test server");

        let server_mut: &mut Server = &mut server.clone();
        let mut locked_channel = Channel::create_server_channel(
            &harness.db,
            server_mut,
            DataCreateServerChannel {
                channel_type: v0::LegacyServerChannelType::Text,
                name: "Hidden Channel".to_string(),
                description: None,
                nsfw: Some(false),
                voice: None,
            },
            true,
        )
        .await
        .expect("Failed to make new channel");

        let role = Role::create(&harness.db, &server, "Show Hidden Channel".to_string())
            .await
            .expect("Failed to create the role");

        let mut overrides = HashMap::new();
        overrides.insert(
            role.id.clone(),
            OverrideField {
                a: (ChannelPermission::ViewChannel) as i64,
                d: 0,
            },
        );

        let partial = PartialChannel {
            name: None,
            owner: None,
            description: None,
            icon: None,
            nsfw: None,
            active: None,
            permissions: None,
            role_permissions: Some(overrides),
            default_permissions: Some(OverrideField {
                a: 0,
                d: ChannelPermission::ViewChannel as i64,
            }),
            last_message_id: None,
            voice: None,
            slowmode: None,
        };
        locked_channel
            .update(&harness.db, partial, vec![])
            .await
            .expect("Failed to update the channel permissions for special role");

        Member::create(&harness.db, &server, &user, Some(channels.clone()))
            .await
            .expect("Failed to create member");
        let member = Reference::from_unchecked(&user.id)
            .as_member(&harness.db, &server.id)
            .await
            .expect("Failed to get member");

        // Second user is not part of the server
        let message = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            locked_channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("<@{}>", second_user.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("0".to_string()),
            false,
            true,
        )
        .await
        .expect("Failed to create message");

        // The mention should not go through here
        assert!(
            message.mentions.is_none() || message.mentions.unwrap().is_empty(),
            "Mention failed to be scrubbed when the user is not part of the server"
        );

        Member::create(&harness.db, &server, &second_user, Some(channels.clone()))
            .await
            .expect("Failed to create second member");
        let mut second_member = Reference::from_unchecked(&second_user.id)
            .as_member(&harness.db, &server.id)
            .await
            .expect("Failed to get second member");

        // Second user cannot see the channel
        let message = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            locked_channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("<@{}>", second_user.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("1".to_string()),
            false,
            true,
        )
        .await
        .expect("Failed to create message");

        // The mention should not go through here
        assert!(
            message.mentions.is_none() || message.mentions.unwrap().is_empty(),
            "Mention failed to be scrubbed when the user cannot see the channel"
        );

        let second_member_roles = vec![role.id.clone()];
        let partial = PartialMember {
            id: None,
            joined_at: None,
            nickname: None,
            pronouns: None,
            avatar: None,
            timeout: None,
            roles: Some(second_member_roles),
            can_publish: None,
            can_receive: None,
            indicator: None,
        };
        second_member
            .update(&harness.db, partial, vec![])
            .await
            .expect("Failed to update the second user's roles");

        // This time the mention SHOULD go through
        let message = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            locked_channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("<@{}>", second_user.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("2".to_string()),
            false,
            true,
        )
        .await
        .expect("Failed to create message");

        // The mention SHOULD go through here
        assert!(
            message.mentions.is_some() && !message.mentions.unwrap().is_empty(),
            "Mention was scrubbed when the user can see the channel"
        );
    }

    #[rocket::async_test]
    async fn message_reply() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (server, channels) = harness.new_server(&user).await;
        let channel = harness.new_channel(&server).await;
        let (_, member, message) = harness.new_message(&user, &server, channels).await;

        // Send a message with a reply
        // Should succeed
        let message_with_reply = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some("Message with reply".to_string()),
                nonce: None,
                attachments: None,
                voice: None,
                replies: Some(vec![v0::ReplyIntent {
                    id: message.id.clone(),
                    mention: false,
                    fail_if_not_exists: Some(true),
                }]),
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("1".to_string()),
            false,
            false,
        )
        .await
        .expect("Failed to create message with reply");

        assert!(
            message_with_reply.replies.is_some(),
            "Message replies is None",
        );

        let replies = message_with_reply.replies.unwrap();

        assert!(!replies.is_empty(), "Message replies is empty",);

        assert_eq!(replies[0], message.id, "Message reply ID does not match",);

        // Delete the message
        message
            .clone()
            .delete(&harness.db)
            .await
            .expect("Failed to delete message");

        // Attempt to create messages with a reply to a deleted message

        // fail_if_not_exists is set to false
        // Should send the message without a reply
        let message_with_missing_reply = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some("Message with missing reply".to_string()),
                nonce: None,
                attachments: None,
                voice: None,
                replies: Some(vec![v0::ReplyIntent {
                    id: message.id.clone(),
                    mention: false,
                    fail_if_not_exists: Some(false),
                }]),
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("3".to_string()),
            false,
            false,
        )
        .await
        .expect("Failed to create message with missing reply");

        assert!(
            message_with_missing_reply.replies.is_none()
                || message_with_missing_reply.replies.unwrap().is_empty(),
            "Message replies exist when they shouldn't",
        );

        // fail_if_not_exists is set to true
        // Should fail to send the message
        Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some("Message with missing reply".to_string()),
                nonce: None,
                attachments: None,
                voice: None,
                replies: Some(vec![v0::ReplyIntent {
                    id: message.id.clone(),
                    mention: false,
                    fail_if_not_exists: Some(true),
                }]),
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("4".to_string()),
            false,
            false,
        )
        .await
        .expect_err("Created message with missing reply and true fail");

        // fail_if_not_exists is not set
        // Should fail to send the message
        Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some("Message with missing reply".to_string()),
                nonce: None,
                attachments: None,
                voice: None,
                replies: Some(vec![v0::ReplyIntent {
                    id: message.id.clone(),
                    mention: false,
                    fail_if_not_exists: None,
                }]),
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(&user.clone().into(&harness.db, Some(&user)).await),
            Some(user.clone().into(&harness.db, Some(&user)).await),
            Some(member.clone().into_model(&user).await),
            user.limits().await,
            IdempotencyKey::unchecked_from_string("4".to_string()),
            false,
            false,
        )
        .await
        .expect_err("Created message with missing reply and none fail");
    }

    #[rocket::async_test]
    async fn mass_mentions_test() {
        let harness = TestHarness::new().await;
        let (_, _, user) = harness.new_user().await;
        let (_, _, other_user) = harness.new_user().await;
        let (server, _) = harness.new_server(&user).await;
        let channel = harness.new_channel(&server).await;
        let role = harness
            .new_role(
                &server,
                1,
                Some(OverrideField {
                    a: (ChannelPermission::MentionEveryone as i64)
                        | (ChannelPermission::MentionRoles as i64),
                    d: 0,
                }),
            )
            .await;
        let (mut other_member, _) = Member::create(&harness.db, &server, &other_user, None)
            .await
            .expect("Failed to add test member");

        // Send a message with an everyone and role mention.
        // Should fail
        let bad_message_with_mentions = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("Mentioning @everyone and role <%{}>", &role.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(
                &other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(
                other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(other_member.clone().into_model(&other_user).await),
            other_user.limits().await,
            IdempotencyKey::unchecked_from_string("1".to_string()),
            false,
            true,
        )
        .await
        .expect_err("Should not have created message with everyone and role pings");

        assert!(
            matches!(
                bad_message_with_mentions.error_type,
                ErrorType::MissingPermission { .. }
            ),
            "Intentional permissions error did not return MissingPermission"
        );

        // Send a mass mention inside a codeblock.
        // Should be undetected and therefor pass
        let message_with_codeblock = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("Mentioning `@everyone` and role `<%{}>`", &role.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(
                &other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(
                other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(other_member.clone().into_model(&other_user).await),
            other_user.limits().await,
            IdempotencyKey::unchecked_from_string("1".to_string()),
            false,
            true,
        )
        .await
        .expect("Failed to create message with everyone and role pings in codeblocks");

        assert!(
            message_with_codeblock.flags.is_none()
                || !MessageFlagsValue(message_with_codeblock.flags.unwrap())
                    .has(MessageFlags::MentionsEveryone),
            "Message flags mentions everyone when inside codeblock",
        );

        assert!(
            message_with_codeblock.role_mentions.is_none(),
            "Role mentions detected when inside codeblock"
        );

        other_member.roles.push(role.id.clone());
        harness
            .db
            .update_member(
                &other_member.id,
                &PartialMember {
                    avatar: None,
                    id: None,
                    joined_at: None,
                    nickname: None,
                    pronouns: None,
                    roles: Some(vec![role.id.clone()]),
                    timeout: None,
                    can_publish: None,
                    can_receive: None,
                    indicator: None,
                },
                vec![],
            )
            .await
            .expect("Failed to add role to user");

        // Send a message with an everyone and role mention.
        // Should succeed
        let message_with_mentions = Message::create_from_api(
            &harness.db,
            &harness.amqp,
            channel.clone(),
            v0::DataMessageSend {
                content: Some(format!("Mentioning @everyone and role <%{}>", &role.id)),
                nonce: None,
                attachments: None,
                voice: None,
                replies: None,
                embeds: None,
                masquerade: None,
                interactions: None,
                flags: None,
                auto_ack: false,
            },
            v0::MessageAuthor::User(
                &other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(
                other_user
                    .clone()
                    .into(&harness.db, Some(&other_user))
                    .await,
            ),
            Some(other_member.clone().into_model(&other_user).await),
            other_user.limits().await,
            IdempotencyKey::unchecked_from_string("1".to_string()),
            false,
            true,
        )
        .await
        .expect("Failed to create message with everyone and role pings");

        assert!(
            message_with_mentions.flags.is_some(),
            "Message flags is None",
        );

        assert!(
            MessageFlagsValue(message_with_mentions.flags.unwrap())
                .has(MessageFlags::MentionsEveryone),
            "Message flags does not mention everyone. Flag value is {}",
            message_with_mentions.flags.unwrap()
        );

        assert!(
            message_with_mentions.role_mentions.is_some(),
            "Message has no role mentions"
        );
    }

    async fn send_external_emoji(
        harness: &TestHarness,
        session: &Session,
        channel: &Channel,
        body: Value,
    ) -> Status {
        harness
            .client
            .post(format!("/channels/{}/messages", channel.id()))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(body.to_string())
            .dispatch()
            .await
            .status()
    }

    async fn assert_external_emoji_gated(field: &str, body: impl Fn(&str) -> Value) {
        let harness = TestHarness::new().await;
        let (_, _, owner) = harness.new_user().await;
        let (server, channels) = harness.new_server(&owner).await;
        let (other_server, _) = harness.new_server(&owner).await;
        let emoji = harness.new_emoji(&other_server, &owner).await;

        let (_, session, user) = harness.new_user().await;
        Member::create(&harness.db, &server, &user, Some(channels))
            .await
            .expect("Failed to create member");

        let allowed = harness.new_channel(&server).await;
        let mut denied = harness.new_channel(&server).await;
        denied
            .update(
                &harness.db,
                PartialChannel {
                    default_permissions: Some(OverrideField {
                        a: 0,
                        d: ChannelPermission::UseExternalEmojis as i64,
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .expect("Failed to deny UseExternalEmojis");

        let body = body(&emoji.id);

        assert_eq!(
            send_external_emoji(&harness, &session, &allowed, body.clone()).await,
            Status::Ok,
            "Sending external emoji in {field} failed with UseExternalEmojis"
        );
        assert_eq!(
            send_external_emoji(&harness, &session, &denied, body).await,
            Status::Forbidden,
            "Sent external emoji in {field} without UseExternalEmojis"
        );
    }

    #[rocket::async_test]
    async fn send_content_external_emoji() {
        assert_external_emoji_gated("content", |id| json!({ "content": format!(":{id}:") })).await;
    }

    #[rocket::async_test]
    async fn send_embed_description_external_emoji() {
        assert_external_emoji_gated(
            "embed description",
            |id| json!({ "embeds": [{ "description": format!(":{id}:") }] }),
        )
        .await;
    }

    #[rocket::async_test]
    async fn send_embed_title_external_emoji() {
        assert_external_emoji_gated(
            "embed title",
            |id| json!({ "embeds": [{ "title": format!(":{id}:") }] }),
        )
        .await;
    }

    #[rocket::async_test]
    async fn send_interactions_reactions_external_emoji() {
        assert_external_emoji_gated(
            "interactions.reactions",
            |id| json!({ "content": "react", "interactions": { "reactions": [id] } }),
        )
        .await;
    }

    #[rocket::async_test]
    async fn restricted_send_messages() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, channels) = harness.new_server(&user).await;
        let path = format!("/channels/{}/messages", channels[0].id());

        let response = harness
            .post_json(&session, path.clone(), json!({ "content": "hi" }))
            .await;
        assert_eq!(response.status(), Status::Ok, "control: unrestricted send");

        harness
            .restrict_user(&mut user, &[v0::UserFlags::RestrictedSendMessages])
            .await;

        let response = harness
            .post_json(&session, path, json!({ "content": "hi" }))
            .await;
        TestHarness::assert_restricted(response, "Send Messages").await;
    }

    #[rocket::async_test]
    async fn restricted_send_attachments() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, channels) = harness.new_server(&user).await;
        let path = format!("/channels/{}/messages", channels[0].id());

        harness
            .restrict_user(&mut user, &[v0::UserFlags::RestrictedSendAttachments])
            .await;

        let response = harness
            .post_json(&session, path.clone(), json!({ "content": "hi" }))
            .await;
        assert_eq!(
            response.status(),
            Status::Ok,
            "plain text should not be restricted"
        );

        let response = harness
            .post_json(
                &session,
                path.clone(),
                json!({ "embeds": [{ "description": "embed" }] }),
            )
            .await;
        TestHarness::assert_restricted(response, "Send Embeds").await;

        // Rejected before the attachment id is resolved, so a fake id is fine
        let response = harness
            .post_json(
                &session,
                path,
                json!({ "attachments": ["01HZZZZZZZZZZZZZZZZZZZZZZZ"] }),
            )
            .await;
        TestHarness::assert_restricted(response, "Send Files").await;
    }

    /// Unrelated restrictions must not block sending a message
    #[rocket::async_test]
    async fn send_with_unrelated_restrictions() {
        let harness = TestHarness::new().await;
        let (_, session, mut user) = harness.new_user().await;
        let (_, channels) = harness.new_server(&user).await;

        harness
            .restrict_user(
                &mut user,
                &[
                    v0::UserFlags::RestrictedSendFriendRequests,
                    v0::UserFlags::RestrictedJoinVoice,
                    v0::UserFlags::RestrictedCreateServer,
                ],
            )
            .await;

        let response = harness
            .post_json(
                &session,
                format!("/channels/{}/messages", channels[0].id()),
                json!({ "content": "hi" }),
            )
            .await;
        assert_eq!(response.status(), Status::Ok);
    }

    /// Insert an unused attachment, as if it had been uploaded to autumn
    async fn new_attachment(harness: &TestHarness, uploader: &User, content_type: &str) -> String {
        let file = File {
            id: Ulid::new().to_string(),
            tag: "attachments".to_string(),
            filename: "voice".to_string(),
            hash: None,
            uploaded_at: None,
            uploader_id: Some(uploader.id.clone()),
            used_for: None,
            deleted: None,
            reported: None,
            metadata: Metadata::Audio,
            content_type: content_type.to_string(),
            size: 1024,
            message_id: None,
            user_id: None,
            server_id: None,
            object_id: None,
        };

        harness
            .db
            .insert_attachment(&file)
            .await
            .expect("Failed to insert attachment");

        file.id
    }

    async fn send_message(
        harness: &TestHarness,
        auth: Header<'static>,
        channel_id: &str,
        body: Value,
    ) -> (Status, Value) {
        let response = harness
            .client
            .post(format!("/channels/{channel_id}/messages"))
            .header(ContentType::JSON)
            .header(auth)
            .body(body.to_string())
            .dispatch()
            .await;

        let status = response.status();
        let body = response
            .into_string()
            .await
            .and_then(|body| serde_json::from_str(&body).ok())
            .unwrap_or(Value::Null);

        (status, body)
    }

    fn session_header(session: &Session) -> Header<'static> {
        Header::new("x-session-token", session.token.clone())
    }

    /// Create a server with a member who can send messages in its default channel
    async fn voice_setup(harness: &TestHarness) -> (Server, Vec<Channel>, Session, User) {
        let (_, session, user) = harness.new_user().await;
        let (server, channels) = harness.new_server(&user).await;
        Member::create(&harness.db, &server, &user, Some(channels.clone()))
            .await
            .expect("Failed to create member");

        (server, channels, session, user)
    }

    #[rocket::async_test]
    async fn voice_message_preview_length() {
        let harness = TestHarness::new().await;
        let (_, channels, session, user) = voice_setup(&harness).await;
        let channel = channels[0].id();

        for (len, expected) in [
            (8, Status::Ok),
            (64, Status::Ok),
            (0, Status::BadRequest),
            (7, Status::BadRequest),
            (65, Status::BadRequest),
        ] {
            let preview: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let (status, body) = send_message(
                &harness,
                session_header(&session),
                channel,
                json!({
                    "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                    "voice": { "preview": preview },
                }),
            )
            .await;

            assert_eq!(status, expected, "Preview of length {len}: {body}");
            if expected == Status::Ok {
                assert_eq!(body["voice"]["preview"], json!(preview));
            }
        }

        // Values must fit in a u8
        let (status, _) = send_message(
            &harness,
            session_header(&session),
            channel,
            json!({
                "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                "voice": { "preview": [256, 0, 0, 0, 0, 0, 0, 0] },
            }),
        )
        .await;
        assert_eq!(status, Status::UnprocessableEntity);
    }

    #[rocket::async_test]
    async fn voice_message_attachment_rules() {
        let harness = TestHarness::new().await;
        let (_, channels, session, user) = voice_setup(&harness).await;
        let channel = channels[0].id();
        let voice = json!({ "preview": [0, 1, 2, 3, 4, 5, 6, 7] });

        let cases = [
            ("no attachment", json!({ "content": "hi", "voice": voice })),
            (
                "two attachments",
                json!({
                    "attachments": [
                        new_attachment(&harness, &user, "audio/ogg").await,
                        new_attachment(&harness, &user, "audio/ogg").await,
                    ],
                    "voice": voice,
                }),
            ),
            (
                "non-audio attachment",
                json!({
                    "attachments": [new_attachment(&harness, &user, "image/png").await],
                    "voice": voice,
                }),
            ),
            (
                "embeds",
                json!({
                    "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                    "voice": voice,
                    "embeds": [{ "title": "embed" }],
                }),
            ),
            (
                "content",
                json!({
                    "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                    "voice": voice,
                    "content": "hi",
                }),
            ),
        ];

        for (case, body) in cases {
            let (status, body) =
                send_message(&harness, session_header(&session), channel, body).await;
            assert_eq!(status, Status::BadRequest, "Voice message with {case}");
            assert_eq!(body["type"], "FailedValidation", "Voice message with {case}");
        }

        let (status, body) = send_message(
            &harness,
            session_header(&session),
            channel,
            json!({
                "attachments": [new_attachment(&harness, &user, "audio/mp4").await],
                "voice": voice,
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["attachments"][0]["content_type"], "audio/mp4");
    }

    #[rocket::async_test]
    async fn voice_message_rejects_bots() {
        let harness = TestHarness::new().await;
        let (server, channels, _, user) = voice_setup(&harness).await;
        let (bot, bot_user) = harness.new_bot(&user).await;
        Member::create(&harness.db, &server, &bot_user, Some(channels.clone()))
            .await
            .expect("Failed to add bot to server");

        let (status, body) = send_message(
            &harness,
            Header::new("x-bot-token", bot.token.clone()),
            channels[0].id(),
            json!({
                "attachments": [new_attachment(&harness, &bot_user, "audio/ogg").await],
                "voice": { "preview": [0, 1, 2, 3, 4, 5, 6, 7] },
            }),
        )
        .await;

        assert_eq!(status, Status::BadRequest);
        assert_eq!(body["type"], "IsBot");
    }

    #[rocket::async_test]
    async fn voice_message_mentions() {
        let harness = TestHarness::new().await;
        let (server, channels, session, user) = voice_setup(&harness).await;
        let channel = channels[0].id();
        let (_, _, other_user) = harness.new_user().await;
        let (_, _, other_message) = harness
            .new_message(&other_user, &server, channels.clone())
            .await;
        let voice = json!({ "preview": [0, 1, 2, 3, 4, 5, 6, 7] });

        // Replies may still mention their author
        let (status, body) = send_message(
            &harness,
            session_header(&session),
            channel,
            json!({
                "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                "voice": voice,
                "replies": [{ "id": other_message.id, "mention": true }],
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(body["mentions"], json!([other_user.id]));
    }

    #[rocket::async_test]
    async fn voice_message_edit_embeds() {
        let harness = TestHarness::new().await;
        let (_, channels, session, user) = voice_setup(&harness).await;
        let channel = channels[0].id();

        let (status, voice_message) = send_message(
            &harness,
            session_header(&session),
            channel,
            json!({
                "attachments": [new_attachment(&harness, &user, "audio/ogg").await],
                "voice": { "preview": [0, 1, 2, 3, 4, 5, 6, 7] },
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{voice_message}");

        let (status, text_message) = send_message(
            &harness,
            session_header(&session),
            channel,
            json!({ "content": "text" }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{text_message}");

        for (message, body, expected) in [
            (&voice_message, json!({ "content": "edited" }), Status::BadRequest),
            (&voice_message, json!({ "embeds": [{ "title": "embed" }] }), Status::Ok),
            (
                &text_message,
                json!({ "content": "edited", "embeds": [{ "title": "embed" }] }),
                Status::Ok,
            ),
        ] {
            let response = harness
                .client
                .patch(format!(
                    "/channels/{channel}/messages/{}",
                    message["_id"].as_str().unwrap()
                ))
                .header(ContentType::JSON)
                .header(session_header(&session))
                .body(body.to_string())
                .dispatch()
                .await;
            assert_eq!(response.status(), expected, "Editing with {body}");
        }

        let voice_message = harness
            .db
            .fetch_message(voice_message["_id"].as_str().unwrap())
            .await
            .expect("Failed to fetch voice message");
        assert!(
            voice_message.embeds.as_ref().is_none_or(|e| e.is_empty()),
            "Embeds added to voice message"
        );
        assert!(voice_message.voice.is_some());
        assert!(voice_message.content.is_none(), "Content added to voice message");

        let text_message = harness
            .db
            .fetch_message(text_message["_id"].as_str().unwrap())
            .await
            .expect("Failed to fetch text message");
        assert!(
            text_message.embeds.is_some_and(|e| !e.is_empty()),
            "Embeds not added to text message"
        );
    }
}
