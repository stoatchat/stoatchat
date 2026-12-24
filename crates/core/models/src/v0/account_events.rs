use iso8601_timestamp::Timestamp;

auto_derived!(
    /// Account lifecycle event for services that hold data about a user,
    /// such as a billing service
    ///
    /// Published as JSON to `api.entitlements.account_events_exchange` with
    /// the routing key `account.<type in snake_case>`.
    #[cfg_attr(feature = "serde", serde(tag = "type"))]
    pub enum AccountEvent {
        /// The account's email changed and the new address is verified
        EmailChanged { user_id: String, email: String },
        /// The account was disabled and its sessions ended
        Disabled { user_id: String },
        /// The user asked for their account to be deleted, which happens
        /// after the given time
        DeletionScheduled { user_id: String, after: Timestamp },
        /// The account was deleted and its personal data removed
        Deleted { user_id: String },
        /// The user was suspended, until the given time if set
        Suspended {
            user_id: String,
            until: Option<Timestamp>,
        },
    }

    /// Account details for services authenticated as entitlement issuers
    pub struct InternalAccount {
        /// User and account id
        pub id: String,
        /// Current email address, absent once the account is deleted
        pub email: Option<String>,
        /// Whether `email` has been verified
        pub email_verified: bool,
        /// Whether the account is disabled
        pub disabled: bool,
        /// Time after which the account will be deleted, if scheduled
        pub deletion_scheduled_after: Option<Timestamp>,
        /// Whether the account has been deleted
        pub deleted: bool,
    }
);

impl AccountEvent {
    /// Id of the user this event is about
    pub fn user_id(&self) -> &str {
        match self {
            AccountEvent::EmailChanged { user_id, .. }
            | AccountEvent::Disabled { user_id }
            | AccountEvent::DeletionScheduled { user_id, .. }
            | AccountEvent::Deleted { user_id }
            | AccountEvent::Suspended { user_id, .. } => user_id,
        }
    }

    /// Routing key this event is published with
    pub fn routing_key(&self) -> &'static str {
        match self {
            AccountEvent::EmailChanged { .. } => "account.email_changed",
            AccountEvent::Disabled { .. } => "account.disabled",
            AccountEvent::DeletionScheduled { .. } => "account.deletion_scheduled",
            AccountEvent::Deleted { .. } => "account.deleted",
            AccountEvent::Suspended { .. } => "account.suspended",
        }
    }
}
