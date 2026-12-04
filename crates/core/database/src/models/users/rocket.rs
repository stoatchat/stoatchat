use revolt_config::config;
use revolt_models::v0;
use revolt_result::Error;
use rocket::http::Status;
use rocket::request::{self, FromRequest, Outcome, Request};

use crate::util::oauth2;
use crate::{Database, Session, User};

#[rocket::async_trait]
impl<'r> FromRequest<'r> for User {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, Self::Error> {
        let user: &Option<User> = request
            .local_cache_async(async {
                let db = request.rocket().state::<Database>().expect("`Database`");

                let header_bot_token = request
                    .headers()
                    .get("x-bot-token")
                    .next()
                    .map(|x| x.to_string());

                let header_oauth_token = request
                    .headers()
                    .get("x-oauth2-token")
                    .next()
                    .map(|x| x.to_string());

                if let Some(bot_token) = header_bot_token {
                    if let Ok(bot) = db.fetch_bot_by_token(&bot_token).await
                        && let Ok(user) = db.fetch_user(&bot.id).await
                    {
                        return Some(user);
                    }
                } else if let Some(header_oauth_token) = header_oauth_token {
                    let config = config().await;

                    let claims = oauth2::decode_token(
                        &config.api.security.token_secret,
                        &header_oauth_token,
                    )
                    .ok()?;

                    // access the scope required for the route stored in the request local cache set via `OAuth2Scoped`
                    let required_scope: v0::OAuth2Scope = request
                        .local_cache(|| None::<crate::OAuth2Scope>)
                        .as_ref()
                        .copied()?
                        .into();

                    if (claims.scopes.contains(&v0::OAuth2Scope::Full)
                        || claims.scopes.contains(&required_scope))
                        && let Ok(user) = db.fetch_user(&claims.sub).await
                    {
                        return Some(user);
                    }
                } else if let Outcome::Success(session) = request.guard::<Session>().await
                    && let Ok(user) = db.fetch_user(&session.user_id).await
                {
                    return Some(user);
                }

                None
            })
            .await;

        if let Some(user) = user {
            Outcome::Success(user.clone())
        } else {
            Outcome::Error((Status::Unauthorized, create_error!(InvalidSession)))
        }
    }
}
