use revolt_database::util::oauth2::{ScopedUser, scopes};
use revolt_models::v0;
use revolt_result::Result;
use rocket::serde::json::Json;

/// # Fetch Self
///
/// Retrieve your user information.
#[openapi(tag = "User Information")]
#[get("/@me")]
pub async fn fetch_self(user: ScopedUser<scopes::ReadIdentify>) -> Result<Json<v0::User>> {
    Ok(Json(user.into_inner().into_self(false).await))
}
