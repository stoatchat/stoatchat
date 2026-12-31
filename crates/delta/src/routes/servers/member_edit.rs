use std::collections::HashSet;

use revolt_database::{
    AuditLogEntryAction, Database, FieldsMember, File, PartialMember, User,
    events::client::EventV1,
    util::{
        permissions::{DatabasePermissionQuery, perms},
        reference::Reference,
    },
    voice::{
        UserVoiceChannel, VoiceClient, get_channel_node, get_user_voice_channel_in_server,
        set_channel_node, set_user_moved_from_voice, set_user_moved_to_voice,
        sync_user_voice_permissions,
    },
};
use revolt_models::v0;

use revolt_permissions::{
    ChannelPermission, calculate_channel_permissions, calculate_server_permissions,
};
use revolt_result::{Result, create_error};
use rocket::{State, form::validate::Contains, serde::json::Json};
use validator::Validate;

use crate::util::audit_log_reason::AuditLogReason;

/// # Edit Member
///
/// Edit a member by their id.
#[openapi(tag = "Server Members")]
#[patch("/<server_id>/members/<member_id>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    reason: AuditLogReason,
    server_id: Reference<'_>,
    member_id: Reference<'_>,
    data: Json<v0::DataMemberEdit>,
) -> Result<Json<v0::Member>> {
    let mut data = data.into_inner();
    data.validate().map_err(|error| {
        create_error!(FailedValidation {
            error: error.to_string()
        })
    })?;

    // Fetch server and member
    let server = server_id.as_server(db).await?;
    let target_user = member_id.as_user(db).await?;
    let mut member = member_id.as_member(db, &server.id).await?;

    // Fetch our currrent permissions
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    let permissions = calculate_server_permissions(&mut query).await;

    if server.owner != user.id
        && !user.privileged
        && db.fetch_member(&server.id, &user.id).await.is_err()
    {
        return Err(create_error!(NotElevated));
    }

    // Fetch target permissions
    let mut target_query = DatabasePermissionQuery::new(db, &target_user)
        .server(&server)
        .member(&member);
    let target_permissions = calculate_server_permissions(&mut target_query).await;

    // Check permissions in server
    if data.remove.contains(&v0::FieldsMember::JoinedAt) {
        return Err(create_error!(InvalidOperation));
    }

    if data.nickname.is_some() || data.remove.contains(&v0::FieldsMember::Nickname) {
        if user.id == member.id.user {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ChangeNickname)?;
        } else {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ManageNicknames)?;
        }
    }

    if (data.pronouns.is_some() || data.remove.contains(&v0::FieldsMember::Pronouns))
        && user.id != member.id.user
    {
        return Err(create_error!(InvalidOperation));
    }

    if data.indicator.is_some() || data.remove.contains(&v0::FieldsMember::Indicator) {
        if user.id != member.id.user {
            return Err(create_error!(InvalidOperation));
        }

        if data.indicator.is_some() && !user.can_use_indicator().await {
            return Err(create_error!(MissingEntitlement {
                entitlement: v0::EntitlementKey::UpcomingSubscription.id().to_string()
            }));
        }
    }

    if data.avatar.is_some() || data.remove.contains(&v0::FieldsMember::Avatar) {
        if user.id == member.id.user {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::ChangeAvatar)?;
        } else if data.remove.contains(&v0::FieldsMember::Avatar) {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::RemoveAvatars)?;
        } else {
            return Err(create_error!(InvalidOperation));
        }
    }

    if data.roles.is_some() || data.remove.contains(&v0::FieldsMember::Roles) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::AssignRoles)?;
    }

    if data.timeout.is_some() || data.remove.contains(&v0::FieldsMember::Timeout) {
        if data.timeout.is_some() {
            if member.id.user == user.id {
                return Err(create_error!(CannotTimeoutYourself));
            }

            if target_permissions.has_channel_permission(ChannelPermission::TimeoutMembers) {
                return Err(create_error!(IsElevated));
            }
        }

        permissions.throw_if_lacking_channel_permission(ChannelPermission::TimeoutMembers)?;
    }

    if data.can_publish.is_some() || data.remove.contains(&v0::FieldsMember::CanPublish) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::MuteMembers)?;
    }

    if data.can_receive.is_some() || data.remove.contains(&v0::FieldsMember::CanReceive) {
        permissions.throw_if_lacking_channel_permission(ChannelPermission::DeafenMembers)?;
    }

    if data.voice_channel.is_some() && data.remove.contains(&v0::FieldsMember::VoiceChannel) {
        return Err(create_error!(InvalidOperation));
    }

    if data.voice_channel.is_some() || data.remove.contains(&v0::FieldsMember::VoiceChannel) {
        if !voice_client.is_enabled() {
            return Err(create_error!(LiveKitUnavailable));
        };

        if member.id.user != user.id {
            permissions.throw_if_lacking_channel_permission(ChannelPermission::MoveMembers)?;
        }
    }

    let new_voice_channel = if let Some(new_channel) = &data.voice_channel {
        // ensure the channel we are moving them to is in the server and is a voice channel

        let channel = Reference::from_unchecked(new_channel)
            .as_channel(db)
            .await
            .map_err(|_| create_error!(UnknownChannel))?;

        if channel.server().is_none_or(|v| v != member.id.server) {
            Err(create_error!(UnknownChannel))?
        }

        let channel_permissions =
            calculate_channel_permissions(&mut query.clone().channel(&channel)).await;
        channel_permissions.throw_if_lacking_channel_permission(ChannelPermission::Connect)?;

        if get_user_voice_channel_in_server(&target_user.id, &server.id)
            .await?
            .is_none()
        {
            Err(create_error!(NotConnected))?
        };

        Some(channel)
    } else {
        None
    };

    // Resolve our ranking
    let our_ranking = query.get_member_rank().unwrap_or(i64::MIN);

    // Check that we have permissions to act against this member
    if member.id.user != user.id
        && member.get_ranking(query.server_ref().as_ref().unwrap()) <= our_ranking
    {
        return Err(create_error!(NotElevated));
    }

    // Check permissions against roles in diff
    if let Some(roles) = &data.roles {
        let current_roles = member.roles.iter().collect::<HashSet<&String>>();

        let new_roles = roles.iter().collect::<HashSet<&String>>();
        let added_roles: Vec<&&String> = new_roles.difference(&current_roles).collect();

        for role_id in added_roles {
            if let Some(role) = server.roles.get(*role_id) {
                if role.rank <= our_ranking {
                    return Err(create_error!(NotElevated));
                }

                if role.is_managed() {
                    return Err(create_error!(InvalidOperation));
                }
            } else {
                return Err(create_error!(InvalidRole));
            }
        }

        data.roles = Some(new_roles.into_iter().cloned().collect()) // deduplicate the roles.
    }

    // Apply edits to the member object
    let v0::DataMemberEdit {
        nickname,
        pronouns,
        avatar,
        roles,
        timeout,
        remove,
        can_publish,
        can_receive,
        voice_channel: _,
        indicator,
    } = data;

    let mut partial = PartialMember {
        nickname,
        pronouns,
        roles,
        timeout,
        can_publish,
        can_receive,
        indicator,
        ..Default::default()
    };

    // 1. Remove fields from object
    if remove.contains(&v0::FieldsMember::Avatar)
        && let Some(avatar) = &member.avatar
    {
        db.mark_attachment_as_deleted(&avatar.id).await?;
    }

    // 2. Apply new avatar
    if let Some(avatar) = avatar {
        partial.avatar = Some(File::use_user_avatar(db, &avatar, &user.id, &user.id).await?);
    }

    let remove = remove
        .into_iter()
        .map(Into::into)
        .collect::<Vec<FieldsMember>>();

    let before = member.generate_diff(&partial, &remove);

    member.update(db, partial.clone(), remove.clone()).await?;

    AuditLogEntryAction::MemberEdit {
        user: member.id.user.clone(),
        before,
        after: partial,
    }
    .insert(
        db,
        server.id.clone(),
        reason,
        user.id.clone(),
        Some(member.id.user.clone()),
    )
    .await;

    if let Some(new_voice_channel) = new_voice_channel {
        if let Some(channel) = get_user_voice_channel_in_server(&target_user.id, &server.id).await?
        {
            let old_node = get_channel_node(&channel).await?.unwrap();

            let new_node = match get_channel_node(new_voice_channel.id()).await? {
                Some(node) => node,
                None => {
                    set_channel_node(new_voice_channel.id(), &old_node).await?;
                    old_node.clone()
                }
            };

            let new_user_voice_channel = UserVoiceChannel::from_channel(&new_voice_channel);
            let old_user_voice_channel = UserVoiceChannel {
                id: channel.clone(),
                server_id: new_user_voice_channel.server_id.clone(),
            };

            set_user_moved_from_voice(&channel, &new_user_voice_channel, &target_user.id).await?;
            set_user_moved_to_voice(
                new_voice_channel.id(),
                &old_user_voice_channel,
                &target_user.id,
            )
            .await?;

            let mut query = perms(db, &target_user).channel(&new_voice_channel);
            let permissions = calculate_channel_permissions(&mut query).await;

            voice_client
                .create_room(&new_node, &new_voice_channel)
                .await?;
            let token = voice_client
                .create_token(&new_node, db, &target_user, permissions, &new_voice_channel)
                .await?;

            voice_client
                .remove_user(&old_node, &target_user.id, &channel)
                .await?;

            EventV1::UserMoveVoiceChannel {
                node: new_node,
                from: channel,
                to: new_voice_channel.id().to_string(),
                token,
            }
            .p(target_user.id.clone())
            .await;
        };
    } else if (can_publish.is_some()
        || can_receive.is_some()
        || remove.contains(FieldsMember::CanPublish)
        || remove.contains(FieldsMember::CanReceive))
        && let Some(channel) = get_user_voice_channel_in_server(&target_user.id, &server.id).await?
    {
        let node = get_channel_node(&channel).await?.unwrap();
        let channel = Reference::from_unchecked(&channel).as_channel(db).await?;

        sync_user_voice_permissions(
            db,
            voice_client,
            &node,
            &user,
            &channel,
            Some(&server),
            None,
        )
        .await?;
    };

    if remove.contains(&FieldsMember::VoiceChannel)
        && let Some(channel) = get_user_voice_channel_in_server(&target_user.id, &server.id).await?
    {
        let node = get_channel_node(&channel).await?.unwrap();

        voice_client.remove_user(&node, &user.id, &channel).await?;
    };

    Ok(Json(member.into_model(&target_user).await))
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
    async fn member_indicator_requires_entitlement_and_hides_when_lost() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (server, _) = harness.new_server(&user).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .unwrap();
        let token = Header::new("x-session-token", session.token.to_string());
        let route = format!("/servers/{}/members/{}", server.id, user.id);

        let response = harness
            .client
            .patch(&route)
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
            .patch(&route)
            .header(token.clone())
            .json(&serde_json::json!({ "indicator": 1 }))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let edited: v0::Member = response.into_json().await.unwrap();
        assert_eq!(edited.indicator, Some(v0::UserIndicator::Fiddling));

        grant(&harness, &user.id, Timestamp::UNIX_EPOCH, 2).await;

        let response = harness
            .client
            .get(&route)
            .header(token.clone())
            .dispatch()
            .await;
        let fetched: v0::Member = response.into_json().await.unwrap();
        assert_eq!(fetched.indicator, None);

        let response = harness
            .client
            .get(format!("/servers/{}/members", server.id))
            .header(token.clone())
            .dispatch()
            .await;
        let all: v0::AllMemberResponse = response.into_json().await.unwrap();
        assert!(all.members.iter().all(|member| member.indicator.is_none()));

        // Stored value comes back when re-granted
        grant(&harness, &user.id, future, 3).await;

        let response = harness
            .client
            .get(&route)
            .header(token)
            .dispatch()
            .await;
        let fetched: v0::Member = response.into_json().await.unwrap();
        assert_eq!(fetched.indicator, Some(v0::UserIndicator::Fiddling));
    }

    #[rocket::async_test]
    async fn member_indicator_is_self_only() {
        let harness = TestHarness::new().await;
        let (_, session, user) = harness.new_user().await;
        let (_, _, other_user) = harness.new_user().await;
        let (server, _) = harness.new_server(&user).await;
        Member::create(&harness.db, &server, &user, None)
            .await
            .unwrap();
        Member::create(&harness.db, &server, &other_user, None)
            .await
            .unwrap();

        let future = Timestamp::now_utc().checked_add(Duration::days(30)).unwrap();
        grant(&harness, &user.id, future, 1).await;
        grant(&harness, &other_user.id, future, 1).await;

        // Even the server owner can't set another member's indicator
        let response = harness
            .client
            .patch(format!("/servers/{}/members/{}", server.id, other_user.id))
            .header(Header::new("x-session-token", session.token.to_string()))
            .json(&serde_json::json!({ "indicator": 1 }))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::BadRequest);
    }
}
