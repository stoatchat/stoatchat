use revolt_result::Error;
use rocket::http::Status;
use rocket::request::{self, FromRequest, Outcome, Request};

use crate::util::oauth2;
use crate::{Authentication, Database, Session, User};

/// Resolves who the request is authenticated as
#[rocket::async_trait]
impl<'r> FromRequest<'r> for Authentication {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, Self::Error> {
        let authentication: &Result<Authentication, Error> = request
            .local_cache_async(async {
                let db = request.rocket().state::<Database>().expect("`Database`");

                let header_bot_token = request.headers().get("x-bot-token").next();
                let header_oauth_token = request.headers().get("x-oauth2-token").next();

                if let Some(bot_token) = header_bot_token {
                    if let Ok(bot) = db.fetch_bot_by_token(bot_token).await
                        && let Ok(user) = db.fetch_user(&bot.id).await
                    {
                        return Ok(Authentication::Bot(user));
                    }
                } else if let Some(oauth_token) = header_oauth_token {
                    return oauth2::authenticate(db, oauth_token)
                        .await
                        .map(|(user, claims)| Authentication::OAuth2 { user, claims });
                } else if let Outcome::Success(session) = request.guard::<Session>().await
                    && let Ok(user) = db.fetch_user(&session.user_id).await
                {
                    return Ok(Authentication::Session(user));
                }

                Err(create_error!(InvalidSession))
            })
            .await;

        match authentication {
            Ok(authentication) => Outcome::Success(authentication.clone()),
            Err(error) => Outcome::Error((Status::Unauthorized, error.clone())),
        }
    }
}

/// A user authenticated with a session or bot token.
///
/// OAuth2 tokens are rejected, routes which accept them should use `ScopedUser` instead.
#[rocket::async_trait]
impl<'r> FromRequest<'r> for User {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, Self::Error> {
        match request.guard::<Authentication>().await {
            Outcome::Success(Authentication::Session(user) | Authentication::Bot(user)) => {
                Outcome::Success(user)
            }
            Outcome::Success(Authentication::OAuth2 { .. }) => {
                Outcome::Error((Status::Unauthorized, create_error!(NotAuthenticated)))
            }
            Outcome::Error(error) => Outcome::Error(error),
            Outcome::Forward(status) => Outcome::Forward(status),
        }
    }
}
