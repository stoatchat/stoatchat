use revolt_database::{Database, Session};
use revolt_models::v0;
use revolt_result::{create_database_error, create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;

/// # Push Subscribe
///
/// Create a new Web Push subscription.
///
/// If an existing subscription exists on this session, it will be removed.
#[openapi(tag = "Web Push")]
#[post("/subscribe", data = "<data>")]
pub async fn subscribe(
    db: &State<Database>,
    mut session: Session,
    data: Json<v0::WebPushSubscription>,
) -> Result<EmptyResponse> {
    let data = data.into_inner();

    // "apn" and "fcm" route to native providers, anything else is fetched by pushd
    if !matches!(data.endpoint.as_str(), "apn" | "fcm")
        && !revolt_config::config()
            .await
            .pushd
            .vapid
            .is_allowed_endpoint(&data.endpoint)
    {
        return Err(create_error!(FailedValidation {
            error: "endpoint is not a supported push service".to_string()
        }));
    }

    session.subscription = Some(data.into());
    session
        .save(db)
        .await
        .map(|_| EmptyResponse)
        .map_err(|_| create_database_error!("save", "session"))
}
