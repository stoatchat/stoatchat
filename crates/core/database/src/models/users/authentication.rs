use revolt_models::v0;

use crate::{User, util::oauth2::Claims};

/// How the current request was authenticated
#[derive(Debug, Clone)]
pub enum Authentication {
    /// Authenticated with a session token
    Session(User),
    /// Authenticated with a bot token
    Bot(User),
    /// Authenticated with an OAuth2 access token
    OAuth2 { user: User, claims: Claims },
}

impl Authentication {
    /// The user this request is acting as
    pub fn user(&self) -> &User {
        match self {
            Authentication::Session(user)
            | Authentication::Bot(user)
            | Authentication::OAuth2 { user, .. } => user,
        }
    }

    /// Take the user this request is acting as
    pub fn into_user(self) -> User {
        match self {
            Authentication::Session(user)
            | Authentication::Bot(user)
            | Authentication::OAuth2 { user, .. } => user,
        }
    }

    /// Whether this request may access something requiring `scope`
    ///
    /// users/bots always return true, oauth tokens require the select scope.
    pub fn has_scope(&self, scope: v0::OAuth2Scope) -> bool {
        match self {
            Authentication::Session(_) | Authentication::Bot(_) => true,
            Authentication::OAuth2 { claims, .. } => {
                claims.scopes.contains(&v0::OAuth2Scope::Full) || claims.scopes.contains(&scope)
            }
        }
    }
}
