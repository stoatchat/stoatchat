use mongodb::options::FindOptions;
use revolt_result::Result;

use crate::{AuditLogEntry, AuditLogQuery, MongoDb};

use super::AbstractAuditLogs;

static COL: &str = "audit_logs";

#[async_trait]
impl AbstractAuditLogs for MongoDb {
    /// Inserts an entry into the server's audit log
    async fn insert_audit_log_entry(&self, entry: &AuditLogEntry) -> Result<()> {
        query!(self, insert_one, COL, entry).map(|_| ())
    }

    /// Fetches a server's audit logs using the provided query options
    async fn get_server_audit_logs(
        &self,
        server: &str,
        query: AuditLogQuery,
    ) -> Result<Vec<AuditLogEntry>> {
        let mut filter = doc! {
            "server": server
        };

        // Go oldest first when paging forwards, or we'd skip entries
        let oldest_first = query.after.is_some() && query.before.is_none();

        if let Some(user) = query.user {
            filter.insert("user", user);
        };

        if let Some(target) = query.target {
            filter.insert("target", target);
        }

        if let Some(types) = query.r#type {
            filter.insert("action.type", doc! { "$in": types });
        };

        if let Some(doc) = match (query.before, query.after) {
            (Some(before), Some(after)) => Some(doc! {
                "$lt": before,
                "$gt": after
            }),
            (Some(before), _) => Some(doc! {
                "$lt": before
            }),
            (_, Some(after)) => Some(doc! {
                "$gt": after
            }),
            _ => None,
        } {
            filter.insert("_id", doc);
        };

        let mut logs: Vec<AuditLogEntry> = self
            .find_with_options(
                COL,
                filter,
                FindOptions::builder()
                    .limit(query.limit)
                    .sort(doc! { "_id": if oldest_first { 1 } else { -1 } })
                    .build(),
            )
            .await
            .map_err(|_| create_database_error!("find", COL))?;

        // Flip it back so the newest is still first
        if oldest_first {
            logs.reverse();
        }

        Ok(logs)
    }
}
