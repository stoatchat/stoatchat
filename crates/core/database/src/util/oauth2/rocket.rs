use revolt_models::v0;
use revolt_okapi::openapi3::{OAuthFlows, SecurityScheme, SecuritySchemeData};
use revolt_result::Error;
use revolt_rocket_okapi::request::{OpenApiFromRequest, RequestHeaderInput};
use rocket::{
    Request,
    http::Status,
    request::{self, FromRequest, Outcome},
};

use crate::{Authentication, Database, util::oauth2::scopes::ScopedAccount};

use super::{ScopedUser, scopes::OAuth2Scope};

#[rocket::async_trait]
impl<'r, Scope: OAuth2Scope> FromRequest<'r> for ScopedUser<Scope> {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, Self::Error> {
        match request.guard::<Authentication>().await {
            Outcome::Success(authentication) => {
                if authentication.has_scope(Scope::MODEL) {
                    Outcome::Success(ScopedUser::new(authentication.into_user()))
                } else {
                    Outcome::Error((
                        Status::Unauthorized,
                        create_error!(MissingScope {
                            scope: Scope::MODEL.to_string()
                        }),
                    ))
                }
            }
            Outcome::Error(error) => Outcome::Error(error),
            Outcome::Forward(status) => Outcome::Forward(status),
        }
    }
}

impl<'r, Scope: OAuth2Scope> OpenApiFromRequest<'r> for ScopedUser<Scope> {
    fn from_request_input(
        _gen: &mut revolt_rocket_okapi::r#gen::OpenApiGenerator,
        _name: String,
        _required: bool,
    ) -> revolt_rocket_okapi::Result<RequestHeaderInput> {
        Ok(RequestHeaderInput::Security(
            "OAuth2".to_owned(),
            SecurityScheme {
                description: Some(
                    "Authenticates either a regular user/bot, or an OAuth token with specific scopes."
                        .to_owned(),
                ),
                extensions: Default::default(),
                data: SecuritySchemeData::OAuth2 {
                    flows: OAuthFlows::AuthorizationCode {
                        authorization_url: "todo".to_string(),
                        token_url: "todo".to_string(),
                        refresh_url: Some("todo".to_string()),
                        scopes: revolt_okapi::map! {
                            v0::OAuth2Scope::ReadIdentify.to_string() => "".to_string(),
                            v0::OAuth2Scope::ReadServers.to_string() => "".to_string(),
                            v0::OAuth2Scope::WriteFiles.to_string() => "".to_string(),
                            v0::OAuth2Scope::Events.to_string() => "".to_string(),
                            v0::OAuth2Scope::Full.to_string() => "".to_string(),
                        },
                        extensions: Default::default(),
                    },
                },
            },
            revolt_okapi::map! {
                "OAuth2".to_owned() => vec![Scope::MODEL.to_string()]
            },
        ))
    }
}

#[rocket::async_trait]
impl<'r, Scope: OAuth2Scope> FromRequest<'r> for ScopedAccount<Scope> {
    type Error = Error;

    async fn from_request(request: &'r Request<'_>) -> request::Outcome<Self, Self::Error> {
        let db: &Database = request.rocket().state().expect("database");
        match request.guard::<Authentication>().await {
            Outcome::Success(authentication) => {
                if let Authentication::Bot(_) = authentication {
                    return Outcome::Error((Status::Forbidden, create_error!(IsBot)));
                }

                if authentication.has_scope(Scope::MODEL)
                    && let Ok(account) = db.fetch_account(&authentication.user().id).await
                {
                    Outcome::Success(ScopedAccount::new(account))
                } else if authentication.has_scope(Scope::MODEL) {
                    // failed to fetch the account somehow
                    Outcome::Error((Status::InternalServerError, create_error!(InternalError)))
                } else {
                    Outcome::Error((
                        Status::Unauthorized,
                        create_error!(MissingScope {
                            scope: Scope::MODEL.to_string()
                        }),
                    ))
                }
            }
            Outcome::Error(error) => Outcome::Error(error),
            Outcome::Forward(status) => Outcome::Forward(status),
        }
    }
}

impl<'r, Scope: OAuth2Scope> OpenApiFromRequest<'r> for ScopedAccount<Scope> {
    fn from_request_input(
        _gen: &mut revolt_rocket_okapi::r#gen::OpenApiGenerator,
        _name: String,
        _required: bool,
    ) -> revolt_rocket_okapi::Result<RequestHeaderInput> {
        Ok(RequestHeaderInput::Security(
            "OAuth2".to_owned(),
            SecurityScheme {
                description: Some(
                    "Authenticates either a regular user by account, or an OAuth token with specific scopes."
                        .to_owned(),
                ),
                extensions: Default::default(),
                data: SecuritySchemeData::OAuth2 {
                    flows: OAuthFlows::AuthorizationCode {
                        authorization_url: "todo".to_string(),
                        token_url: "todo".to_string(),
                        refresh_url: Some("todo".to_string()),
                        scopes: revolt_okapi::map! {
                            v0::OAuth2Scope::ReadIdentify.to_string() => "".to_string(),
                            v0::OAuth2Scope::ReadServers.to_string() => "".to_string(),
                            v0::OAuth2Scope::WriteFiles.to_string() => "".to_string(),
                            v0::OAuth2Scope::Events.to_string() => "".to_string(),
                            v0::OAuth2Scope::Full.to_string() => "".to_string(),
                        },
                        extensions: Default::default(),
                    },
                },
            },
            revolt_okapi::map! {
                "OAuth2".to_owned() => vec![Scope::MODEL.to_string()]
            },
        ))
    }
}
