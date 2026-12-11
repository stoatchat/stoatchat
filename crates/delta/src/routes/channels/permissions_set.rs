use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    voice::{sync_voice_permissions, VoiceClient},
    AuditLogEntryAction, Channel, Database, User,
};
use revolt_models::v0;
use revolt_permissions::{ChannelPermission, Override, OverrideField, PermissionQuery, calculate_channel_permissions};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use crate::util::audit_log_reason::AuditLogReason;

/// # Set Role Permission
///
/// Sets permissions for the specified role in this channel.
///
/// Channel must be a `TextChannel`.
#[openapi(tag = "Channel Permissions")]
#[put("/<target>/permissions/<role_id>", data = "<data>", rank = 2)]
pub async fn set_role_permissions(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    user: User,
    reason: AuditLogReason,
    target: Reference<'_>,
    role_id: String,
    data: Json<v0::DataSetRolePermissions>,
) -> Result<Json<v0::Channel>> {
    let channel = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&channel);
    let permissions: revolt_permissions::PermissionValue =
        calculate_channel_permissions(&mut query).await;

    query.set_server_from_channel().await;

    permissions.throw_if_lacking_channel_permission(ChannelPermission::ManagePermissions)?;

    if let Some(server) = query.server_ref() {
        if let Some(role) = server.roles.get(&role_id) {
            if server.owner != user.id
                && role.rank <= query.get_member_rank().unwrap_or(i64::MIN)
            {
                return Err(create_error!(NotElevated));
            }

            let current_value: Option<Override> = match &channel {
                Channel::TextChannel {
                    role_permissions, ..
                } => role_permissions.get(&role_id).map(|&field| field.into()),
                _ => None,
            };

            permissions
                .throw_permission_override(current_value, &data.permissions)
                .await?;

            let mut new_channel = channel.clone();
            let override_field: OverrideField = data.permissions.clone().into();
            let server_id = server.id.clone();

            new_channel
                .set_role_permission(db, &role_id, data.permissions.clone().into())
                .await?;

            sync_voice_permissions(db, voice_client, &new_channel, Some(server), Some(&role_id))
                .await?;

            AuditLogEntryAction::ChannelRolePermissionsEdit {
                channel: new_channel.id().to_string(),
                role: role_id,
                permissions: override_field,
            }
            .insert(db, server_id, reason, user.id, None)
            .await;

            Ok(Json(new_channel.into()))
        } else {
            Err(create_error!(NotFound))
        }
    } else {
        Err(create_error!(InvalidOperation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::test::TestHarness;
    use revolt_database::{Member, PartialMember, PartialRole};
    use revolt_models::v0;
    use revolt_result::{Error, ErrorType};
    use rocket::http::{Header, Status};

    #[rocket::async_test]
    async fn cannot_lift_channel_deny_for_permission_missing_in_channel() {
        let harness = TestHarness::new().await;
        let (_, _, owner) = harness.new_user().await;
        let (_, session, moderator) = harness.new_user().await;

        let (server, _) = harness.new_server(&owner).await;
        let mut channel = harness.new_channel(&server).await;

        let (mut member, _) = Member::create(&harness.db, &server, &moderator, None)
            .await
            .expect("Failed to add moderator member");

        let manage_role = harness
            .new_role(
                &server,
                0,
                Some(OverrideField {
                    a: ChannelPermission::ManagePermissions as i64,
                    d: 0,
                }),
            )
            .await;

        // "Helpers" has ManageMessages server-wide...
        let mut helpers = harness
            .new_role(
                &server,
                1,
                Some(OverrideField {
                    a: ChannelPermission::ManageMessages as i64,
                    d: 0,
                }),
            )
            .await;
        helpers
            .update(
                &harness.db,
                &server.id,
                PartialRole {
                    rank: Some(1),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .expect("Failed to re-rank helpers role");

        // ...but the owner denies it in this channel.
        channel
            .set_role_permission(
                &harness.db,
                &helpers.id,
                OverrideField {
                    a: 0,
                    d: ChannelPermission::ManageMessages as i64,
                },
            )
            .await
            .expect("Failed to set channel deny");

        member
            .update(
                &harness.db,
                PartialMember {
                    roles: Some(vec![manage_role.id, helpers.id.clone()]),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .expect("Failed to assign roles");

        let res = harness
            .client
            .put(format!(
                "/channels/{}/permissions/{}",
                channel.id(),
                helpers.id
            ))
            .header(Header::new("x-session-token", session.token))
            .json(&v0::DataSetRolePermissions {
                permissions: Override {
                    allow: ChannelPermission::ManageMessages as u64,
                    deny: 0,
                },
            })
            .dispatch()
            .await;

        assert_eq!(res.status(), Status::Forbidden);
        assert!(matches!(
            res.into_json::<Error>().await.unwrap().error_type,
            ErrorType::CannotGiveMissingPermissions
        ));
    }
}
