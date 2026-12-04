use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};

use revolt_result::{Error, Result, create_error};

use crate::{Authentication, Database, User, util::oauth2};

/// Resolves who the request is authenticated as.
#[async_trait::async_trait]
impl<S> FromRequestParts<S> for Authentication
where
    Database: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Authentication> {
        if let Some(cached) = parts.extensions.get::<Result<Authentication>>() {
            return cached.clone();
        }

        let db = Database::from_ref(state);

        let authentication =
            if let Some(Ok(bot_token)) = parts.headers.get("x-bot-token").map(|v| v.to_str()) {
                match db.fetch_bot_by_token(bot_token).await {
                    Ok(bot) => db.fetch_user(&bot.id).await.map(Authentication::Bot),
                    Err(err) => Err(err),
                }
            } else if let Some(Ok(session_token)) =
                parts.headers.get("x-session-token").map(|v| v.to_str())
            {
                match db.fetch_session_by_token(session_token).await {
                    Ok(session) => db
                        .fetch_user(&session.user_id)
                        .await
                        .map(Authentication::Session),
                    Err(err) => Err(err),
                }
            } else if let Some(Ok(oauth_token)) = parts
                .headers
                .get("x-oauth2-token")
                .map(|v| v.to_str())
                .or_else(|| parts.headers.get("authorization").map(|v| v.to_str()))
                && let Some(oauth_token) = oauth_token.strip_prefix("Bearer ")
            {
                oauth2::authenticate(&db, oauth_token)
                    .await
                    .map(|(user, claims)| Authentication::OAuth2 { user, claims })
            } else {
                Err(create_error!(NotAuthenticated))
            };

        parts.extensions.insert(authentication.clone());

        authentication
    }
}

/// A user authenticated with a session or bot token.
///
/// OAuth2 tokens are rejected, routes which accept them use `ScopedUser` instead.
#[async_trait::async_trait]
impl<S> FromRequestParts<S> for User
where
    Database: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<User> {
        match Authentication::from_request_parts(parts, state).await? {
            Authentication::Session(user) | Authentication::Bot(user) => Ok(user),
            Authentication::OAuth2 { .. } => Err(create_error!(NotAuthenticated)),
        }
    }
}
