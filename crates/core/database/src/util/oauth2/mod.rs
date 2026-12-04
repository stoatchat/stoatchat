use chrono::{TimeDelta, Utc};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode, errors::Error};
use redis_kiss::AsyncCommands;
use revolt_models::v0;
use revolt_result::Result;
use serde::{Deserialize, Serialize};

pub mod scopes;
pub use scopes::ScopedUser;

#[cfg(feature = "rocket-impl")]
pub mod rocket;

#[cfg(feature = "axum-impl")]
pub mod axum;

pub use jsonwebtoken::errors::{Error as JWTError, ErrorKind as JWTErrorKind};
use ulid::Ulid;

use crate::{Database, User};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TokenType {
    Auth,
    Access,
    Refresh,
}

impl TokenType {
    pub fn lifetime(self) -> TimeDelta {
        match self {
            TokenType::Access => TimeDelta::weeks(1),
            TokenType::Auth => TimeDelta::minutes(5),
            TokenType::Refresh => TimeDelta::weeks(4),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub jti: String,
    pub sub: String,
    pub exp: i64,

    pub r#type: TokenType,
    pub client_id: String,
    pub scopes: Vec<v0::OAuth2Scope>,
    pub redirect_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_challange_method: Option<v0::OAuth2CodeChallangeMethod>,
}

#[allow(clippy::too_many_arguments)]
pub fn encode_token(
    token_secret: &str,
    token_type: TokenType,
    user_id: String,
    client_id: String,
    redirect_uri: String,
    scopes: Vec<v0::OAuth2Scope>,
    code_challange_method: Option<v0::OAuth2CodeChallangeMethod>,
) -> Result<String, Error> {
    let now = Utc::now();

    let exp = now.checked_add_signed(token_type.lifetime()).unwrap();

    let claims = Claims {
        jti: Ulid::new().to_string(),
        sub: user_id,
        exp: exp.timestamp(),

        r#type: token_type,
        client_id,
        scopes,
        redirect_uri,
        code_challange_method,
    };

    let encoding_key = EncodingKey::from_secret(token_secret.as_bytes());

    encode(&Header::default(), &claims, &encoding_key)
}

pub fn decode_token(token_secret: &str, code: &str) -> Result<Claims, Error> {
    let decoding_key = DecodingKey::from_secret(token_secret.as_bytes());

    let data = decode(
        code,
        &decoding_key,
        &Validation::new(jsonwebtoken::Algorithm::HS256),
    )?;

    Ok(data.claims)
}

/// Resolve an OAuth2 access token into its respective user.
///
/// This does not check scopes.
pub async fn authenticate(db: &Database, token: &str) -> Result<(User, Claims)> {
    let config = revolt_config::config().await;

    let claims = decode_token(&config.api.security.token_secret, token).map_err(|err| {
        if *err.kind() == JWTErrorKind::ExpiredSignature {
            create_error!(ExpiredToken)
        } else {
            create_error!(NotAuthenticated)
        }
    })?;

    if claims.r#type != TokenType::Access {
        return Err(create_error!(NotAuthenticated));
    }

    let user = db
        .fetch_user(&claims.sub)
        .await
        .map_err(|_| create_error!(NotAuthenticated))?;

    Ok((user, claims))
}

pub async fn add_code_challange(token: &str, code_challenge: &str) -> Result<()> {
    let mut conn = redis_kiss::get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?;

    conn.pset_ex::<_, _, ()>(
        format!("oauth2:{token}:code_challenge"),
        code_challenge,
        TokenType::Access.lifetime().num_milliseconds() as usize,
    )
    .await
    .map_err(|_| create_error!(InternalError))?;

    Ok(())
}

pub async fn get_code_challange(token: &str) -> Result<Option<String>> {
    let mut conn = redis_kiss::get_connection()
        .await
        .map_err(|_| create_error!(InternalError))?;

    conn.get(format!("oauth2:{token}:code_challenge"))
        .await
        .map_err(|_| create_error!(InternalError))
}
