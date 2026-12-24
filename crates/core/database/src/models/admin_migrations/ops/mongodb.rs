use crate::{MongoDb, SHARED_TEST_DATABASE};

use super::AbstractMigrations;

mod init;
mod scripts;

#[async_trait]
impl AbstractMigrations for MongoDb {
    #[cfg(test)]
    /// Drop the database
    async fn drop_database(&self) {
        self.db().drop().await.ok();
    }

    /// Migrate the database
    async fn migrate_database(&self) -> Result<(), ()> {
        // Test processes share one database; the first of each run recreates it.
        if std::env::var("TEST_DB").is_ok() && self.1 == SHARED_TEST_DATABASE {
            let lock = test_lock::acquire(self).await;
            if lock.claim_run().await {
                info!("New test run, recreating database {}.", self.1);
                self.db()
                    .drop()
                    .await
                    .expect("Failed to drop test database");
            }
            self.migrate_database_unlocked().await;
            lock.release().await;
        } else {
            self.migrate_database_unlocked().await;
        }

        Ok(())
    }
}

impl MongoDb {
    async fn migrate_database_unlocked(&self) {
        info!("Migrating the database.");

        let list = self.list_database_names().await.expect(
            "Failed to connect to MongoDB. Check that it is running and that \
                `database.mongodb` in Revolt.toml points to it",
        );

        if list.iter().any(|x| x == &self.1) {
            scripts::migrate_database(self).await;
        } else {
            init::create_database(self).await;
        }
    }
}

/// Stored in a separate database so the test database doesn't look initialised early.
mod test_lock {
    use std::sync::OnceLock;
    use std::time::Duration;

    use bson::{DateTime, Document, doc};
    use mongodb::error::{ErrorKind, WriteFailure};

    use crate::MongoDb;

    const LOCK_ID: &str = "migrate";
    const STALE_AFTER: Duration = Duration::from_secs(60);

    pub struct Lock {
        col: mongodb::Collection<Document>,
        runs: mongodb::Collection<Document>,
        owner: String,
    }

    /// Shared by all processes of a nextest run
    fn run_id() -> &'static str {
        static RUN_ID: OnceLock<String> = OnceLock::new();
        RUN_ID.get_or_init(|| {
            std::env::var("NEXTEST_RUN_ID").unwrap_or_else(|_| ulid::Ulid::new().to_string())
        })
    }

    pub async fn acquire(db: &MongoDb) -> Lock {
        let lock_db = db.database(&format!("{}_lock", db.1));
        let col = lock_db.collection::<Document>("locks");
        let runs = lock_db.collection::<Document>("runs");
        let owner = ulid::Ulid::new().to_string();

        loop {
            match col
                .insert_one(doc! {
                    "_id": LOCK_ID,
                    "owner": &owner,
                    "acquired_at": DateTime::now(),
                })
                .await
            {
                Ok(_) => return Lock { col, runs, owner },
                Err(err) if is_duplicate_key(&err) => {
                    let stale_before = DateTime::from_millis(
                        DateTime::now().timestamp_millis() - STALE_AFTER.as_millis() as i64,
                    );

                    col.delete_one(doc! {
                        "_id": LOCK_ID,
                        "acquired_at": { "$lt": stale_before },
                    })
                    .await
                    .ok();

                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => panic!("Failed to acquire test migration lock: {err}"),
            }
        }
    }

    impl Lock {
        /// Returns true for the first process of a new run.
        pub async fn claim_run(&self) -> bool {
            let previous = self
                .runs
                .find_one_and_update(
                    doc! { "_id": "current" },
                    doc! { "$set": { "run_id": run_id() } },
                )
                .upsert(true)
                .await
                .expect("Failed to read test run id");

            previous.and_then(|d| d.get_str("run_id").ok().map(str::to_owned))
                != Some(run_id().to_string())
        }

        pub async fn release(self) {
            self.col
                .delete_one(doc! { "_id": LOCK_ID, "owner": &self.owner })
                .await
                .expect("Failed to release test migration lock");
        }
    }

    fn is_duplicate_key(err: &mongodb::error::Error) -> bool {
        matches!(
            &*err.kind,
            ErrorKind::Write(WriteFailure::WriteError(e)) if e.code == 11000
        )
    }
}
