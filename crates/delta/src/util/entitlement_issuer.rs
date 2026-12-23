use revolt_config::config;
use revolt_result::{Error, create_error};
use rocket::{
    http::Status,
    request::{FromRequest, Outcome, Request},
};
use subtle::ConstantTimeEq;

/// Issuer authenticated to set entitlements
///
/// Extracts the bearer secret from the `Authorization` header and matches it
/// against the config key `api.entitlements.issuers`. When no issuers are
/// configured the internal entitlements API does not exist and this responds
/// with 404.
pub struct EntitlementIssuer(pub String);

#[async_trait]
impl<'r> FromRequest<'r> for EntitlementIssuer {
    type Error = Error;

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, Self::Error> {
        let config = config().await;
        let issuers = &config.api.entitlements.issuers;

        if issuers.is_empty() {
            return Outcome::Error((Status::NotFound, create_error!(NotFound)));
        }

        let Some(secret) = req
            .headers()
            .get_one("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|secret| !secret.is_empty())
        else {
            return Outcome::Error((Status::Unauthorized, create_error!(NotAuthenticated)));
        };

        // use a constant time comparison so response timing can't be used to find the secret
        match issuers.iter().find(|(_, secrets)| {
            secrets
                .iter()
                .any(|candidate| bool::from(candidate.as_bytes().ct_eq(secret.as_bytes())))
        }) {
            Some((name, _)) => Outcome::Success(Self(name.clone())),
            None => Outcome::Error((Status::Unauthorized, create_error!(NotAuthenticated))),
        }
    }
}
