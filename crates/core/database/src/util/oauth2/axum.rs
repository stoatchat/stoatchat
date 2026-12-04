use axum::{
    extract::{FromRef, FromRequestParts},
    http::request::Parts,
};
use revolt_result::{Error, Result};

use crate::{Authentication, Database, util::oauth2::scopes::ScopedAccount};

use super::{ScopedUser, scopes::OAuth2Scope};

#[async_trait::async_trait]
impl<S, Scope> FromRequestParts<S> for ScopedUser<Scope>
where
    Database: FromRef<S>,
    S: Send + Sync,
    Scope: OAuth2Scope,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let authentication = Authentication::from_request_parts(parts, state).await?;

        if authentication.has_scope(Scope::MODEL) {
            Ok(ScopedUser::new(authentication.into_user()))
        } else {
            Err(create_error!(MissingScope {
                scope: Scope::MODEL.to_string()
            }))
        }
    }
}

#[async_trait::async_trait]
impl<S, Scope> FromRequestParts<S> for ScopedAccount<Scope>
where
    Database: FromRef<S>,
    S: Send + Sync,
    Scope: OAuth2Scope,
{
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self> {
        let authentication = Authentication::from_request_parts(parts, state).await?;

        if let Authentication::Bot(_) = authentication {
            return Err(create_error!(IsBot));
        }

        if !authentication.has_scope(Scope::MODEL) {
            return Err(create_error!(MissingScope {
                scope: Scope::MODEL.to_string()
            }));
        }

        let db = Database::from_ref(state);

        db.fetch_account(&authentication.user().id)
            .await
            .map(ScopedAccount::new)
            .map_err(|_| create_error!(InternalError))
    }
}
