use revolt_database::{
    iso8601_timestamp::{Duration, Timestamp},
    util::oauth2::TokenType,
    Database, AMQP,
};
use revolt_result::Result;
use tokio::time::sleep;
use tracing::error;

use crate::traced_run;

async fn prune(db: &Database, lifetime: Duration) -> Result<()> {
    let deauthorized_bots = db.fetch_deauthorized_authorized_bots().await?;

    for bot in deauthorized_bots {
        if let Some(deauthorized_at) = &bot.deauthorized_at
            && deauthorized_at.saturating_add(lifetime) < Timestamp::now_utc()
        {
            db.delete_authorized_bot(&bot.id).await?;
        }
    }

    Ok(())
}

pub async fn task(db: Database, _: AMQP) -> Result<()> {
    let lifetime = Duration::new(TokenType::Access.lifetime().num_seconds(), 0);

    loop {
        // errors are logged rather than returned, so a failed prune doesn't restart the task
        if let Err(error) = traced_run("prune_authorized_bots", prune(&db, lifetime)).await {
            error!(?error, "Failed to prune deauthorized bots");
        }

        // 1 hour
        sleep(std::time::Duration::from_secs(60 * 60)).await;
    }
}
