use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    sync::OnceLock,
    time::Duration,
};

use crate::{
    AMQP, Channel, Database, File, MFAMethod, Message, RatelimitEvent,
    events::{client::EventV1, rabbit::SystemNoticeMessage},
    util::email::{Template, Templates, email_templates, send_email},
};

use futures::future::join_all;
use iso8601_timestamp::Timestamp;
use once_cell::sync::Lazy;
use rand::seq::SliceRandom;
use regex::{Regex, RegexBuilder};
use revolt_config::{FeaturesLimits, PartialFeaturesLimits, config};
use revolt_models::v0::{self, EntitlementKey, SYSTEM_USER_ID, UserBadges, UserFlags};
use revolt_presence::filter_online;
use revolt_result::{Result, create_error};
use serde_json::json;
use ulid::Ulid;

/// The 31st of December 9999
const FOREVER: Timestamp =
    Timestamp::UNIX_EPOCH.saturating_add(iso8601_timestamp::Duration::days(2_932_896));

/// Entitlement keys granted through `api.entitlements.grant_to_everyone`
/// Cached here because it is possible immutable data on a hot path.
/// This assumes the config will not change while running
/// (there is currently no mechanism for doing so, so this is a relatively safe bet).
async fn granted_to_everyone() -> &'static [EntitlementKey] {
    static GRANTED: OnceLock<Vec<EntitlementKey>> = OnceLock::new();
    if let Some(keys) = GRANTED.get() {
        return keys;
    }

    let config = config().await;
    let keys = config
        .api
        .entitlements
        .grant_to_everyone
        .iter()
        .filter_map(|id| {
            let key = EntitlementKey::from_id(id);
            if key.is_none() {
                log::warn!(
                    "Ignoring unknown entitlement {id} in api.entitlements.grant_to_everyone"
                );
            }
            key
        })
        .collect();

    GRANTED.get_or_init(|| keys)
}

/// Resolved `features.limits.entitlement`, cached like [`granted_to_everyone`]
pub async fn entitlement_limits() -> &'static HashMap<EntitlementKey, PartialFeaturesLimits> {
    static LIMITS: OnceLock<HashMap<EntitlementKey, PartialFeaturesLimits>> = OnceLock::new();
    if let Some(limits) = LIMITS.get() {
        return limits;
    }

    let config = config().await;
    let limits = &config.features.limits;
    let body_limit = limits.global.body_limit_size;

    for (tier, sizes) in [
        ("new_user", &limits.new_user.file_upload_size_limit),
        ("default", &limits.default.file_upload_size_limit),
    ] {
        for (tag, &size) in sizes {
            if size > body_limit {
                log::warn!(
                    "features.limits.{tier}.file_upload_size_limit.{tag} ({size}) exceeds features.limits.global.body_limit_size ({body_limit})"
                );
            }
        }
    }

    let mut resolved = HashMap::new();
    for (name, partial) in &limits.entitlement {
        let Some(key) = EntitlementKey::ALL
            .iter()
            .find(|key| key.id().eq_ignore_ascii_case(name)) // env vars are always lowercase
            .copied()
        else {
            log::warn!("Ignoring unknown entitlement {name} in features.limits.entitlement");
            continue;
        };

        for (tag, &size) in partial.file_upload_size_limit.iter().flatten() {
            if !limits.default.file_upload_size_limit.contains_key(tag) {
                log::warn!(
                    "features.limits.entitlement.{name}.file_upload_size_limit.{tag} is not a known upload tag"
                );
            }
            if size > body_limit {
                log::warn!(
                    "features.limits.entitlement.{name}.file_upload_size_limit.{tag} ({size}) exceeds features.limits.global.body_limit_size ({body_limit})"
                );
            }
        }

        resolved.insert(key, partial.clone());
    }

    LIMITS.get_or_init(|| resolved)
}

auto_derived_partial!(
    /// # User
    pub struct User {
        /// Unique Id
        #[serde(rename = "_id")]
        pub id: String,
        /// Username
        pub username: String,
        /// Discriminator
        pub discriminator: String,
        /// Display name
        #[serde(skip_serializing_if = "Option::is_none")]
        pub display_name: Option<String>,
        /// User's pronouns
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub pronouns: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        /// Avatar attachment
        pub avatar: Option<File>,
        /// Relationships with other users
        #[serde(skip_serializing_if = "Option::is_none")]
        pub relations: Option<Vec<Relationship>>,

        /// Bitfield of user badges
        #[serde(skip_serializing_if = "Option::is_none")]
        pub badges: Option<i32>,
        /// User's current status
        #[serde(skip_serializing_if = "Option::is_none")]
        pub status: Option<UserStatus>,
        /// User's profile page
        #[serde(skip_serializing_if = "Option::is_none")]
        pub profile: Option<UserProfile>,

        /// Enum of user flags
        #[serde(skip_serializing_if = "Option::is_none")]
        pub flags: Option<i32>,
        /// Whether this user is privileged
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub privileged: bool,
        /// Bot information
        #[serde(skip_serializing_if = "Option::is_none")]
        pub bot: Option<BotInformation>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub ratelimit_overrides: Option<Vec<String>>,

        /// Time until user is unsuspended
        #[serde(skip_serializing_if = "Option::is_none")]
        pub suspended_until: Option<Timestamp>,
        /// Last acknowledged policy change
        pub last_acknowledged_policy_change: Timestamp,

        /// Entitlements granted by external issuers
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub entitlements: Option<Vec<Entitlement>>,

        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub indicator: Option<v0::UserIndicator>,
    },
    "PartialUser"
);

auto_derived!(
    /// Optional fields on user object
    pub enum FieldsUser {
        Avatar,
        StatusText,
        StatusPresence,
        ProfileContent,
        ProfileBackground,
        DisplayName,
        Pronouns,
        Indicator,

        // internal fields
        Suspension,
        None,
    }

    /// User's relationship with another user (or themselves)
    pub enum RelationshipStatus {
        None,
        User,
        Friend,
        Outgoing,
        Incoming,
        Blocked,
        BlockedOther,
    }

    /// Relationship entry indicating current status with other user
    pub struct Relationship {
        #[serde(rename = "_id")]
        pub id: String,
        pub status: RelationshipStatus,
    }

    /// Entitlement granted to a user by an external issuer
    pub struct Entitlement {
        /// Entitlement key
        pub key: EntitlementKey,
        /// Time at which this entitlement stops granting access
        pub expires_at: Timestamp,
        /// Revision of this entitlement, only ever increases
        pub revision: i64,
        /// Name of the issuer that last set this entitlement
        pub source: String,
        /// Start of the holder's current streak of access
        pub since: Timestamp,
        /// Time at which this entitlement was last set
        pub updated_at: Timestamp,
    }

    /// Presence status
    pub enum Presence {
        /// User is online
        Online,
        /// User is not currently available
        Idle,
        /// User is focusing / will only receive mentions
        Focus,
        /// User is busy / will not receive any notifications
        Busy,
        /// User appears to be offline
        Invisible,
    }

    /// User's active status
    #[derive(Default)]
    pub struct UserStatus {
        /// Custom status text
        #[serde(skip_serializing_if = "Option::is_none")]
        pub text: Option<String>,
        /// Current presence option
        #[serde(skip_serializing_if = "Option::is_none")]
        pub presence: Option<Presence>,
    }

    /// User's profile
    #[derive(Default)]
    pub struct UserProfile {
        /// Text content on user's profile
        #[serde(skip_serializing_if = "Option::is_none")]
        pub content: Option<String>,
        /// Background visible on user's profile
        #[serde(skip_serializing_if = "Option::is_none")]
        pub background: Option<File>,
    }

    /// Bot information for if the user is a bot
    pub struct BotInformation {
        /// Id of the owner of this bot
        pub owner: String,
    }

    /// Enumeration providing a hint to the type of user we are handling
    pub enum UserHint {
        /// Could be either a user or a bot
        Any,
        /// Only match bots
        Bot,
        /// Only match users
        User,
    }
);

pub static DISCRIMINATOR_SEARCH_SPACE: Lazy<HashSet<String>> = Lazy::new(|| {
    let mut set = (2..9999)
        .map(|v| format!("{:0>4}", v))
        .collect::<HashSet<String>>();

    for discrim in [
        123, 1234, 1111, 2222, 3333, 4444, 5555, 6666, 7777, 8888, 9999, 1488,
    ] {
        set.remove(&format!("{:0>4}", discrim));
    }

    set.into_iter().collect()
});

static BLOCKED_USERNAME_PATTERNS: Lazy<Regex> = Lazy::new(|| {
    RegexBuilder::new("`{3}|(discord|rvlt|guilded|stt)\\.gg|(revolt|stoat)\\.chat|https?:\\/\\/")
        .case_insensitive(true)
        .build()
        .unwrap()
});

static USERNAME_CODEPOINT_REGEX: Lazy<Regex> = Lazy::new(|| {
    RegexBuilder::new("^(\\p{L}|[\\d_.-])+$")
        .case_insensitive(true)
        .build()
        .unwrap()
});

/// Notices which can be sent to a user from the official system account
///
/// Sent as-is in push notifications so clients can localize them
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type")]
pub enum SystemNotice {
    /// Users password was changed
    PasswordChanged,
    /// Users email was changed
    EmailChanged { from: String, to: String },
    /// MFA methods were updated
    MfaUpdated {
        add: Option<Vec<MFAMethod>>,
        remove: Option<Vec<MFAMethod>>,
    },
    /// Notice from platform moderation
    ModerationNotice { content: String },
    /// Notice regarding a bot owned by the user
    BotNotice { content: String },
}

impl SystemNotice {
    /// Render this notice as message content
    pub fn content(&self) -> String {
        match self {
            SystemNotice::PasswordChanged => {
                "Your password was changed. If this wasn't you, reset your password immediately."
                    .to_string()
            }
            SystemNotice::EmailChanged { from, to } => format!(
                "Your account email was changed from `{from}` to `{to}`. If this wasn't you, contact support immediately."
            ),
            SystemNotice::MfaUpdated { add, remove } => format!(
                "Your two-factor authentication settings were updated ({}). If this wasn't you, contact support immediately.",
                Self::describe_mfa_changes(add, remove)
            ),
            SystemNotice::ModerationNotice { content } | SystemNotice::BotNotice { content } => {
                content.clone()
            }
        }
    }

    /// Shorten free-form content to its first line, as push payloads are size limited
    pub fn for_push(&self) -> SystemNotice {
        let shorten = |content: &str| match content.split_once('\n') {
            Some((first, _)) => format!("{}...", first.trim_end()),
            None => content.to_string(),
        };

        match self {
            SystemNotice::ModerationNotice { content } => SystemNotice::ModerationNotice {
                content: shorten(content),
            },
            SystemNotice::BotNotice { content } => SystemNotice::BotNotice {
                content: shorten(content),
            },
            notice => notice.clone(),
        }
    }

    /// Localization key clients use to render this notice in a push notification
    pub fn localization_key(&self) -> &'static str {
        match self {
            SystemNotice::PasswordChanged => "push.system.password_changed",
            SystemNotice::EmailChanged { .. } => "push.system.email_changed",
            SystemNotice::MfaUpdated { .. } => "push.system.mfa_updated",
            SystemNotice::ModerationNotice { .. } => "push.system.moderation_notice",
            SystemNotice::BotNotice { .. } => "push.system.bot_notice",
        }
    }

    /// Describe added and removed MFA methods, e.g. `added: authenticator app; removed: recovery codes`
    fn describe_mfa_changes(
        add: &Option<Vec<MFAMethod>>,
        remove: &Option<Vec<MFAMethod>>,
    ) -> String {
        let describe = |factors: &Option<Vec<MFAMethod>>| {
            factors
                .iter()
                .flatten()
                .map(|factor| match factor {
                    MFAMethod::Password => "password",
                    MFAMethod::Recovery => "recovery codes",
                    MFAMethod::Totp => "authenticator app",
                })
                .collect::<Vec<_>>()
                .join(", ")
        };

        let added = describe(add);
        let removed = describe(remove);

        match (added.is_empty(), removed.is_empty()) {
            (false, false) => format!("added: {added}; removed: {removed}"),
            (false, true) => format!("added: {added}"),
            (true, false) => format!("removed: {removed}"),
            (true, true) => unreachable!("At least one change must be provided"),
        }
    }

    /// Pick the email template and template variables for this notice
    fn email<'a>(
        &self,
        templates: &'a Templates,
        email: &str,
    ) -> (&'a Template, serde_json::Value) {
        match self {
            SystemNotice::PasswordChanged => (
                &templates.password_changed,
                json!({ "email": email, "url": templates.password_changed.url }),
            ),
            SystemNotice::EmailChanged { from, to } => (
                &templates.email_changed,
                json!({ "email": email, "from": from, "to": to }),
            ),
            SystemNotice::MfaUpdated { add, remove } => (
                &templates.mfa_updated,
                json!({ "email": email, "changes": Self::describe_mfa_changes(add, remove) }),
            ),
            SystemNotice::ModerationNotice { content } => (
                &templates.moderation_notice,
                json!({ "email": email, "content": content }),
            ),
            SystemNotice::BotNotice { content } => (
                &templates.bot_notice,
                json!({ "email": email, "content": content }),
            ),
        }
    }
}

pub struct UserFlagsValue(pub i32);

impl UserFlagsValue {
    pub fn has(&self, flag: UserFlags) -> bool {
        self.has_value(flag as u32)
    }
    pub fn has_value(&self, bit: u32) -> bool {
        let mask = 1 << bit;
        self.0 & mask == mask
    }

    pub fn set(&mut self, flag: UserFlags, toggle: bool) -> &mut Self {
        self.set_value(flag as u32, toggle)
    }
    pub fn set_value(&mut self, bit: u32, toggle: bool) -> &mut Self {
        if toggle {
            self.0 |= 1 << bit;
        } else {
            self.0 &= !(1 << bit);
        }
        self
    }
}

#[allow(clippy::derivable_impls)]
impl Default for User {
    fn default() -> Self {
        Self {
            id: Default::default(),
            username: Default::default(),
            discriminator: Default::default(),
            display_name: Default::default(),
            pronouns: Default::default(),
            avatar: Default::default(),
            relations: Default::default(),
            badges: Default::default(),
            status: Default::default(),
            profile: Default::default(),
            flags: Default::default(),
            privileged: Default::default(),
            bot: Default::default(),
            suspended_until: Default::default(),
            ratelimit_overrides: Default::default(),
            last_acknowledged_policy_change: Timestamp::UNIX_EPOCH,
            entitlements: Default::default(),
            indicator: Default::default(),
        }
    }
}

#[allow(clippy::disallowed_methods)]
impl User {
    /// Create a new user
    pub async fn create<I, D>(
        db: &Database,
        username: String,
        account_id: I,
        data: D,
    ) -> Result<User>
    where
        I: Into<Option<String>>,
        D: Into<Option<PartialUser>>,
    {
        let new_username = User::sanitise_username(&username).await?;
        User::validate_username(&new_username)?;

        let mut user = User {
            id: account_id.into().unwrap_or_else(|| Ulid::new().to_string()),
            discriminator: User::find_discriminator(db, &new_username, None).await?,
            username: new_username.clone(),
            last_acknowledged_policy_change: Timestamp::now_utc(),
            ..Default::default()
        };

        if let Some(data) = data.into() {
            user.apply_options(data);
        }

        db.insert_user(&user).await?;
        Ok(user)
    }

    /// Fetch the official system account, creating it if it doesn't exist yet
    pub async fn fetch_or_create_system(db: &Database) -> Result<User> {
        if let Ok(user) = db.fetch_user(SYSTEM_USER_ID).await {
            return Ok(user);
        }

        let user = User {
            id: SYSTEM_USER_ID.to_string(),
            username: "Stoat".to_string(),
            discriminator: "0000".to_string(),
            last_acknowledged_policy_change: Timestamp::now_utc(),
            ..Default::default()
        };

        match db.insert_user(&user).await {
            Ok(()) => Ok(user),
            // Another node may have created it concurrently
            Err(_) => db.fetch_user(SYSTEM_USER_ID).await,
        }
    }

    /// Send a direct message to this user from the official system account
    pub async fn send_system_dm(&self, db: &Database, content: String) -> Result<Message> {
        let system = User::fetch_or_create_system(db).await?;
        let channel = Channel::create_dm(db, &system, self).await?;

        let author = system.clone().into_known_static(false).await;

        let mut message = Message {
            id: Ulid::new().to_string(),
            channel: channel.id().to_string(),
            author: system.id.clone(),
            content: Some(content),
            ..Default::default()
        };

        // Push notifications for system DMs are sent separately by `send_system_notice`
        message
            .send_without_notifications(db, Some(author), None, true, true)
            .await?;

        Ok(message)
    }

    /// Notify this user through every available channel: push notification, system DM and email
    pub async fn send_system_notice(
        &self,
        db: &Database,
        amqp: &AMQP,
        notice: SystemNotice,
    ) -> Result<()> {
        let dm_and_push = async {
            let dm = self.send_system_dm(db, notice.content()).await;

            // Link the push to the system DM so clients can navigate to it
            let message = match &dm {
                Ok(message) => Some(SystemNoticeMessage {
                    channel_id: message.channel.clone(),
                    message_id: message.id.clone(),
                    url: format!(
                        "{}/channel/{}/{}",
                        config().await.hosts.app,
                        message.channel,
                        message.id
                    ),
                }),
                Err(_) => None,
            };

            let push = amqp
                .system_notice(&self.id, notice.for_push(), message)
                .await
                .map_err(|_| create_error!(InternalError));

            dm.map(|_| ()).and(push)
        };

        let email = async {
            let config = config().await;
            if config.api.smtp.host.is_empty() {
                return Ok(());
            }

            // Send email
            let address = match &notice {
                SystemNotice::EmailChanged { from, .. } => from.clone(),
                _ => db.fetch_account(&self.id).await?.email,
            };

            let templates = email_templates().await;
            let (template, variables) = notice.email(&templates, &address);
            let template = template.clone();
            let smtp = config.api.smtp.clone();

            // lettre's SMTP transport is blocking, keep it off the async executor
            tokio::task::spawn_blocking(move || send_email(&smtp, address, &template, variables))
                .await
                .map_err(|_| create_error!(InternalError))?
        };

        let (dm_and_push, email) = futures::join!(dm_and_push, email);
        dm_and_push.and(email)
    }

    /// Get limits for this user
    pub async fn limits(&self) -> FeaturesLimits {
        let config = config().await;
        let base = if ulid::Ulid::from_str(&self.id)
            .expect("`ulid`")
            .datetime()
            .elapsed()
            .expect("time went backwards")
            <= Duration::from_secs(3600u64 * config.features.limits.global.new_user_hours as u64)
        {
            config.features.limits.new_user
        } else {
            config.features.limits.default
        };

        let table = entitlement_limits().await;
        if table.is_empty() {
            return base;
        }

        let active = self.active_entitlements().await;
        let overrides: Vec<&PartialFeaturesLimits> = active
            .iter()
            .filter_map(|entitlement| table.get(&entitlement.key))
            .collect();

        if overrides.is_empty() {
            base
        } else {
            base.with_overrides(&overrides)
        }
    }

    /// Entitlements this user currently holds
    ///
    /// Includes entitlements granted to everyone through the config,
    /// unless one with the same key is stored on the user,
    /// in which case db takes precedence.
    pub async fn active_entitlements(&self) -> Vec<Entitlement> {
        let now = Timestamp::now_utc();
        let mut active: Vec<Entitlement> = self
            .entitlements
            .iter()
            .flatten()
            .filter(|entitlement| entitlement.expires_at > now)
            .cloned()
            .collect();

        for &key in granted_to_everyone().await {
            if active.iter().any(|entitlement| entitlement.key == key) {
                continue;
            }

            let created_at: Timestamp = Ulid::from_str(&self.id)
                .map(|id| id.datetime().into())
                .unwrap_or(Timestamp::UNIX_EPOCH);

            active.push(Entitlement {
                key,
                expires_at: FOREVER,
                revision: 0,
                source: "config".to_string(),
                since: created_at,
                updated_at: created_at,
            });
        }

        active
    }

    /// Check whether this user currently holds an entitlement
    pub async fn has_entitlement(&self, key: EntitlementKey) -> bool {
        if granted_to_everyone().await.contains(&key) {
            return true;
        }

        let now = Timestamp::now_utc();
        self.entitlements
            .iter()
            .flatten()
            .any(|entitlement| entitlement.key == key && entitlement.expires_at > now)
    }

    /// Whether this user/bot may set and show indicators
    pub async fn can_use_indicator(&self) -> bool {
        self.bot.is_some()
            || self
                .has_entitlement(EntitlementKey::UpcomingSubscription)
                .await
    }

    /// Indicator, if this user may currently show it
    pub async fn visible_indicator(&self) -> Option<v0::UserIndicator> {
        if self.can_use_indicator().await {
            self.indicator
        } else {
            None
        }
    }

    /// Public badges derived from this user's active entitlements
    ///
    /// Bots and the system user do not receive entitlement badges.
    pub async fn entitlement_badges(&self) -> Vec<v0::EntitlementBadge> {
        if self.bot.is_some() || self.id == SYSTEM_USER_ID {
            return Vec::new();
        }

        let mut badges: Vec<v0::EntitlementBadge> = self
            .active_entitlements()
            .await
            .into_iter()
            .filter(|entitlement| entitlement.key.has_badge())
            .map(|entitlement| v0::EntitlementBadge {
                key: entitlement.key,
                since: entitlement.since,
            })
            .collect();

        badges.sort_by_key(|badge| badge.key.id());
        badges
    }

    /// Get the relationship with another user
    pub fn relationship_with(&self, user_b: &str) -> RelationshipStatus {
        if self.id == user_b {
            return RelationshipStatus::User;
        }

        if let Some(relations) = &self.relations {
            if let Some(relationship) = relations.iter().find(|x| x.id == user_b) {
                return relationship.status.clone();
            }
        }

        RelationshipStatus::None
    }

    pub fn is_friends_with(&self, user_b: &str) -> bool {
        matches!(
            self.relationship_with(user_b),
            RelationshipStatus::Friend | RelationshipStatus::User
        )
    }

    /// Check whether two users have a mutual connection
    ///
    /// This will check if user and user_b share a server or a group.
    pub async fn has_mutual_connection(&self, db: &Database, user_b: &str) -> Result<bool> {
        Ok(!db
            .fetch_mutual_server_ids(&self.id, user_b)
            .await?
            .is_empty()
            || !db
                .fetch_mutual_channel_ids(&self.id, user_b)
                .await?
                .is_empty())
    }

    /// Check if this user can acquire another server
    pub async fn can_acquire_server(&self, db: &Database) -> Result<()> {
        if db.fetch_server_count(&self.id).await? <= self.limits().await.servers {
            Ok(())
        } else {
            Err(create_error!(TooManyServers {
                max: self.limits().await.servers
            }))
        }
    }

    /// Validate a username
    ///
    /// This will check if the username is a blocked name or contains a blocked pattern.
    fn validate_username(username: &str) -> Result<()> {
        if !USERNAME_CODEPOINT_REGEX.is_match(username)
            || !validator::validate_length(username, Some(2), Some(32), None)
        {
            return Err(create_error!(InvalidUsername));
        }

        let username_lowercase = username.to_lowercase();

        const BLOCKED_USERNAMES: &[&str] = &["admin", "revolt", "stoat"];

        if BLOCKED_USERNAMES.contains(&username_lowercase.as_str())
            || BLOCKED_USERNAME_PATTERNS.is_match(username)
        {
            return Err(create_error!(InvalidUsername));
        }

        Ok(())
    }

    /// Sanitise a username
    ///
    /// This will clean up Unicode homoglyphs and pad to the min username length with underscores.
    async fn sanitise_username(username: &str) -> Result<String> {
        let options = decancer::Options::default().retain_capitalization();
        let mut username = decancer::cure(username, options)
            .map_err(|_| create_error!(InvalidUsername))?
            .to_string();

        let config = revolt_config::config().await;
        let username_length_diff = config
            .api
            .users
            .min_username_length
            .saturating_sub(username.len());
        if username_length_diff > 0 {
            username.push_str(&"_".repeat(username_length_diff))
        }

        Ok(username)
    }

    /// Find a user and session ID from a given token and hint
    #[async_recursion]
    pub async fn from_token(db: &Database, token: &str, hint: UserHint) -> Result<(User, String)> {
        match hint {
            UserHint::Bot => Ok((
                db.fetch_user(
                    &db.fetch_bot_by_token(token)
                        .await
                        .map_err(|_| create_error!(InvalidSession))?
                        .id,
                )
                .await?,
                String::new(),
            )),
            UserHint::User => {
                let session = db.fetch_session_by_token(token).await?;
                Ok((db.fetch_user(&session.user_id).await?, session.id))
            }
            UserHint::Any => {
                if let Ok(result) = User::from_token(db, token, UserHint::User).await {
                    Ok(result)
                } else {
                    User::from_token(db, token, UserHint::Bot).await
                }
            }
        }
    }

    /// Helper function to fetch many users as a mutually connected user
    /// (while optimising the online ID query)
    pub async fn fetch_many_ids_as_mutuals(
        db: &Database,
        perspective: &User,
        ids: &[String],
    ) -> Result<Vec<v0::User>> {
        Ok(User::into_known_many(db.fetch_users(ids).await?, perspective).await)
    }

    /// Convert already-fetched users as mutuals from `perspective`
    pub async fn into_known_many(users: Vec<User>, perspective: &User) -> Vec<v0::User> {
        let ids: Vec<String> = users.iter().map(|user| user.id.clone()).collect();
        let online_ids = filter_online(&ids).await;

        join_all(users.into_iter().map(|user| async {
            let is_online = online_ids.contains(&user.id);
            user.into_known(perspective, is_online).await
        }))
        .await
    }

    /// Find a free discriminator for a given username
    pub async fn find_discriminator(
        db: &Database,
        username: &str,
        preferred: Option<(String, String)>,
    ) -> Result<String> {
        let search_space: &HashSet<String> = &DISCRIMINATOR_SEARCH_SPACE;
        let used_discriminators: HashSet<String> = db
            .fetch_discriminators_in_use(username)
            .await?
            .into_iter()
            .collect();

        let available_discriminators: Vec<&String> =
            search_space.difference(&used_discriminators).collect();

        if available_discriminators.is_empty() {
            return Err(create_error!(UsernameTaken));
        }

        if let Some((preferred, target_id)) = preferred {
            if available_discriminators.contains(&&preferred) {
                return Ok(preferred);
            } else {
                if db
                    .has_ratelimited(
                        &target_id,
                        crate::RatelimitEventType::DiscriminatorChange,
                        Duration::from_secs(60 * 60 * 24),
                        1,
                    )
                    .await?
                {
                    return Err(create_error!(DiscriminatorChangeRatelimited));
                }

                RatelimitEvent::create(
                    db,
                    target_id,
                    crate::RatelimitEventType::DiscriminatorChange,
                )
                .await?;
            }
        }

        let mut rng = rand::thread_rng();
        Ok(available_discriminators
            .choose(&mut rng)
            .expect("we can assert this has an element")
            .to_string())
    }

    /// Update a user's username
    pub async fn update_username(&mut self, db: &Database, username: String) -> Result<()> {
        let new_username = User::sanitise_username(&username).await?;
        User::validate_username(&new_username)?;

        if self.username.to_lowercase() == new_username.to_lowercase() {
            self.update(
                db,
                PartialUser {
                    username: Some(new_username),
                    ..Default::default()
                },
                vec![],
            )
            .await
        } else {
            self.update(
                db,
                PartialUser {
                    discriminator: Some(
                        User::find_discriminator(
                            db,
                            &new_username,
                            Some((self.discriminator.to_string(), self.id.clone())),
                        )
                        .await?,
                    ),
                    username: Some(new_username),
                    ..Default::default()
                },
                vec![],
            )
            .await
        }
    }

    /// Set a relationship to another user
    pub async fn set_relationship(
        &mut self,
        db: &Database,
        user_b: &User,
        status: RelationshipStatus,
    ) -> Result<()> {
        db.set_relationship(&self.id, &user_b.id, &status).await?;

        if let RelationshipStatus::None | RelationshipStatus::User = status {
            if let Some(relations) = &mut self.relations {
                relations.retain(|relation| relation.id != user_b.id);
            }
        } else {
            let relation = Relationship {
                id: user_b.id.to_string(),
                status,
            };

            if let Some(relations) = &mut self.relations {
                relations.retain(|relation| relation.id != user_b.id);
                relations.push(relation);
            } else {
                self.relations = Some(vec![relation]);
            }
        }

        Ok(())
    }

    /// Apply a certain relationship between two users
    pub async fn apply_relationship(
        &mut self,
        db: &Database,
        target: &mut User,
        local: RelationshipStatus,
        remote: RelationshipStatus,
    ) -> Result<()> {
        target.set_relationship(db, self, remote).await?;
        self.set_relationship(db, target, local).await?;

        EventV1::UserRelationship {
            id: target.id.clone(),
            user: self.clone().into(db, Some(&*target)).await,
        }
        .p(target.id.clone())
        .await;

        EventV1::UserRelationship {
            id: self.id.clone(),
            user: target.clone().into(db, Some(&*self)).await,
        }
        .p(self.id.clone())
        .await;

        Ok(())
    }

    /// Add another user as a friend
    pub async fn add_friend(
        &mut self,
        db: &Database,
        amqp: &AMQP,
        target: &mut User,
    ) -> Result<()> {
        if target.id == SYSTEM_USER_ID {
            return Err(create_error!(InvalidOperation));
        }

        match self.relationship_with(&target.id) {
            RelationshipStatus::User => Err(create_error!(NoEffect)),
            RelationshipStatus::Friend => Err(create_error!(AlreadyFriends)),
            RelationshipStatus::Outgoing => Err(create_error!(AlreadySentRequest)),
            RelationshipStatus::Blocked => Err(create_error!(Blocked)),
            RelationshipStatus::BlockedOther => Err(create_error!(BlockedByOther)),
            RelationshipStatus::Incoming => {
                // Accept incoming friend request
                _ = amqp.friend_request_accepted(self, target).await;

                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Friend,
                    RelationshipStatus::Friend,
                )
                .await
            }
            RelationshipStatus::None => {
                // Get this user's current count of outgoing friend requests
                let count = self
                    .relations
                    .as_ref()
                    .map(|relations| {
                        relations
                            .iter()
                            .filter(|r| matches!(r.status, RelationshipStatus::Outgoing))
                            .count()
                    })
                    .unwrap_or_default();

                // If we're over the limit, don't allow creating more requests
                if count >= self.limits().await.outgoing_friend_requests {
                    return Err(create_error!(TooManyPendingFriendRequests {
                        max: self.limits().await.outgoing_friend_requests
                    }));
                }

                _ = amqp.friend_request_received(target, self).await;

                // Send the friend request
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Outgoing,
                    RelationshipStatus::Incoming,
                )
                .await
            }
        }
    }

    /// Remove another user as a friend
    pub async fn remove_friend(&mut self, db: &Database, target: &mut User) -> Result<()> {
        match self.relationship_with(&target.id) {
            RelationshipStatus::Friend
            | RelationshipStatus::Outgoing
            | RelationshipStatus::Incoming => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::None,
                    RelationshipStatus::None,
                )
                .await
            }
            _ => Err(create_error!(NoEffect)),
        }
    }

    /// Block another user
    pub async fn block_user(&mut self, db: &Database, target: &mut User) -> Result<()> {
        if target.id == SYSTEM_USER_ID {
            return Err(create_error!(InvalidOperation));
        }

        match self.relationship_with(&target.id) {
            RelationshipStatus::User | RelationshipStatus::Blocked => Err(create_error!(NoEffect)),
            RelationshipStatus::BlockedOther => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Blocked,
                    RelationshipStatus::Blocked,
                )
                .await
            }
            RelationshipStatus::None
            | RelationshipStatus::Friend
            | RelationshipStatus::Incoming
            | RelationshipStatus::Outgoing => {
                self.apply_relationship(
                    db,
                    target,
                    RelationshipStatus::Blocked,
                    RelationshipStatus::BlockedOther,
                )
                .await
            }
        }
    }

    /// Unblock another user
    pub async fn unblock_user(&mut self, db: &Database, target: &mut User) -> Result<()> {
        match self.relationship_with(&target.id) {
            RelationshipStatus::Blocked => match target.relationship_with(&self.id) {
                RelationshipStatus::Blocked => {
                    self.apply_relationship(
                        db,
                        target,
                        RelationshipStatus::BlockedOther,
                        RelationshipStatus::Blocked,
                    )
                    .await
                }
                RelationshipStatus::BlockedOther => {
                    self.apply_relationship(
                        db,
                        target,
                        RelationshipStatus::None,
                        RelationshipStatus::None,
                    )
                    .await
                }
                _ => Err(create_error!(InternalError)),
            },
            _ => Err(create_error!(NoEffect)),
        }
    }

    /// Update user data
    pub async fn update(
        &mut self,
        db: &Database,
        partial: PartialUser,
        remove: Vec<FieldsUser>,
    ) -> Result<()> {
        for field in &remove {
            self.remove_field(field);
        }

        self.apply_options(partial.clone());
        db.update_user(&self.id, &partial, remove.clone()).await?;

        EventV1::UserUpdate {
            id: self.id.clone(),
            data: partial.into(),
            clear: remove.into_iter().map(|v| v.into()).collect(),
            event_id: Some(Ulid::new().to_string()),
        }
        .p(self.id.clone())
        .await;

        Ok(())
    }

    /// Remove a field from User object
    pub fn remove_field(&mut self, field: &FieldsUser) {
        match field {
            FieldsUser::Avatar => self.avatar = None,
            FieldsUser::StatusText => {
                if let Some(x) = self.status.as_mut() {
                    x.text = None;
                }
            }
            FieldsUser::StatusPresence => {
                if let Some(x) = self.status.as_mut() {
                    x.presence = None;
                }
            }
            FieldsUser::ProfileContent => {
                if let Some(x) = self.profile.as_mut() {
                    x.content = None;
                }
            }
            FieldsUser::ProfileBackground => {
                if let Some(x) = self.profile.as_mut() {
                    x.background = None;
                }
            }
            FieldsUser::DisplayName => self.display_name = None,
            FieldsUser::Pronouns => self.pronouns = None,
            FieldsUser::Indicator => self.indicator = None,
            FieldsUser::Suspension => self.suspended_until = None,
            FieldsUser::None => {}
        }
    }

    /// Suspend the user
    ///
    /// - If a duration is specified, the user will be automatically unsuspended after the given time.
    /// - If a reason is specified, an email will be sent.
    pub async fn suspend(
        &mut self,
        db: &Database,
        duration_days: Option<usize>,
        reason: Option<Vec<String>>,
    ) -> Result<()> {
        let mut account = db.fetch_account(&self.id).await?;

        account.disable(db).await?;

        account.delete_all_sessions(db, None).await?;

        let mut flags = UserFlagsValue(self.flags.unwrap_or_default());
        flags.set(UserFlags::Suspended, true);
        let suspended_until = duration_days.and_then(|dur| {
            Timestamp::now_utc().checked_add(iso8601_timestamp::Duration::days(dur as i64))
        });

        self.update(
            db,
            PartialUser {
                flags: Some(flags.0),
                suspended_until,
                ..Default::default()
            },
            vec![],
        )
        .await?;

        crate::amqp::publish_account_event(v0::AccountEvent::Suspended {
            user_id: self.id.clone(),
            until: suspended_until,
        })
        .await;

        if let Some(reason) = reason {
            let config = config().await;

            if !config.api.smtp.host.is_empty() {
                let templates = email_templates().await;

                send_email(
                    &config.api.smtp,
                    account.email.clone(),
                    &templates.suspension,
                    json!({
                        "email": account.email,
                        "list": reason.join(", "),
                        "duration": duration_days,
                        "duration_display": if duration_days.is_some() {
                            "block"
                        } else {
                            "none"
                        }
                    }),
                )
                .map_err(|_| create_error!(InternalError))?;
            }
        }

        Ok(())
    }

    /// Unsuspend the user
    pub async fn unsuspend(&mut self, db: &Database) -> Result<()> {
        let mut flags = UserFlagsValue(self.flags.unwrap_or_default());
        flags.set(UserFlags::Suspended, false);

        self.update(
            db,
            PartialUser {
                flags: Some(flags.0),
                suspended_until: None,
                ..Default::default()
            },
            vec![],
        )
        .await?;

        unimplemented!()
    }

    /// Permanently ban the user
    ///
    /// - If a reason is specified, an email will be sent.
    pub async fn ban(&mut self, _db: &Database, _reason: Option<String>) -> Result<()> {
        // Send ban email (if reason provided)
        unimplemented!()
    }

    /// Mark as deleted
    pub async fn mark_deleted(&mut self, db: &Database) -> Result<()> {
        let mut flags = UserFlagsValue(self.flags.unwrap_or_default());
        flags.set(UserFlags::Deleted, true);

        self.update(
            db,
            PartialUser {
                username: Some(format!("Deleted User {}", self.id)),
                discriminator: Some("0000".to_string()),
                flags: Some(flags.0),
                relations: Some(Vec::new()),
                ..Default::default()
            },
            vec![
                FieldsUser::Avatar,
                FieldsUser::StatusText,
                FieldsUser::StatusPresence,
                FieldsUser::ProfileContent,
                FieldsUser::ProfileBackground,
                FieldsUser::Suspension,
            ],
        )
        .await
    }

    /// Gets the user's badges along with calculating any dynamic badges
    pub async fn get_badges(&self) -> u32 {
        let config = config().await;
        let badges = self.badges.unwrap_or_default() as u32;

        if let Some(cutoff) = config.api.users.early_adopter_cutoff
            && self.id != SYSTEM_USER_ID
            && Ulid::from_string(&self.id).unwrap().timestamp_ms() < cutoff
        {
            return badges + UserBadges::EarlyAdopter as u32;
        };

        badges
    }

    /// Removes all relationships which include the user
    pub async fn clear_relationships(&self, db: &Database) -> Result<()> {
        let user_ids = self
            .relations
            .iter()
            .flatten()
            .map(|relation| relation.id.clone())
            .collect();

        db.clear_user_relationships(&self.id, user_ids).await
    }

    /// Removes user from all joined groups
    pub async fn remove_from_all_groups(&self, db: &Database) -> Result<()> {
        let mut generator = db.find_group_message_channels(&self.id).await?;

        while let Some(groups) = generator.next_n(100).await? {
            let ids = groups
                .into_iter()
                .map(|channel| channel.id().to_string())
                .collect();

            db.remove_user_from_groups(ids, &self.id).await?;
        }

        Ok(())
    }

    /// Deletes the user along with:
    /// - deletes owned bots, servers and messages
    /// - removes user from all groups
    /// - clears relationships
    pub async fn delete(&mut self, db: &Database) -> Result<()> {
        for bot in db.fetch_bots_by_user(&self.id).await? {
            bot.delete(db).await?;
        }

        for server in db.fetch_owned_servers(&self.id).await? {
            server.delete(db).await?;
        }

        self.remove_from_all_groups(db).await?;
        db.clear_memberships(&self.id).await?;
        self.clear_relationships(db).await?;
        db.delete_messages_by_user(&self.id).await?;
        self.mark_deleted(db).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{MFAMethod, SystemNotice, User, UserFlagsValue};
    use revolt_models::v0::UserFlags;

    #[test]
    fn system_notice_for_push() {
        let notice = SystemNotice::ModerationNotice {
            content: "First line  \nSecond line\nThird".to_string(),
        };
        assert_eq!(
            notice.for_push(),
            SystemNotice::ModerationNotice {
                content: "First line...".to_string()
            }
        );

        let notice = SystemNotice::BotNotice {
            content: "Only line".to_string(),
        };
        assert_eq!(notice.for_push(), notice);

        assert_eq!(
            SystemNotice::PasswordChanged.for_push(),
            SystemNotice::PasswordChanged
        );
    }

    #[test]
    fn system_notice_serialization() {
        let notice = SystemNotice::MfaUpdated {
            add: Some(vec![MFAMethod::Totp]),
            remove: None,
        };

        let value = serde_json::to_value(&notice).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "type": "MfaUpdated", "add": ["Totp"], "remove": null })
        );
        assert_eq!(
            serde_json::from_value::<SystemNotice>(value).unwrap(),
            notice
        );

        assert_eq!(
            serde_json::to_value(SystemNotice::PasswordChanged).unwrap(),
            serde_json::json!({ "type": "PasswordChanged" })
        );
    }

    /// Wire values must stay stable: bits 0-3 match the pre-bitfield enum values (1, 2, 4, 8),
    /// and the restriction flags take the next bits without colliding.
    #[test]
    fn user_flags_bit_positions() {
        let expected = [
            (UserFlags::Suspended, 1),
            (UserFlags::Deleted, 2),
            (UserFlags::Banned, 4),
            (UserFlags::Spam, 8),
            (UserFlags::RestrictedSendMessages, 16),
            (UserFlags::RestrictedSendAttachments, 32),
            (UserFlags::RestrictedSendFriendRequests, 64),
            (UserFlags::RestrictedJoinVoice, 128),
            (UserFlags::RestrictedCreateServer, 256),
        ];

        for (flag, value) in expected {
            let mut flags = UserFlagsValue(0);
            flags.set(flag.clone(), true);
            assert_eq!(flags.0, value, "{flag:?}");
            assert!(UserFlagsValue(value).has(flag.clone()));

            // Unsetting one flag must not disturb the others
            let mut all = UserFlagsValue(0b1_1111_1111);
            all.set(flag.clone(), false);
            assert_eq!(all.0, 0b1_1111_1111 & !value, "{flag:?}");
        }
    }

    #[test]
    fn username_validation_blocked_names() {
        let username_admin = "Admin";
        let username_revolt = "Revolt";
        let username_stoat = "Stoat";
        let username_allowed = "Allowed";

        assert!(User::validate_username(username_admin).is_err());
        assert!(User::validate_username(username_revolt).is_err());
        assert!(User::validate_username(username_stoat).is_err());
        assert!(User::validate_username(username_allowed).is_ok());
    }

    #[test]
    fn username_validation_blocked_patterns() {
        let username_grave = "```_test";
        let username_discord = "discord.gg_test";
        let username_rvlt = "rvlt.gg_test";
        let username_guilded = "guilded.gg_test";
        let username_stt = "stt.gg_test";
        let username_revolt = "revolt.chat_test";
        let username_stoat = "stoat.chat_test";
        let username_http = "http://_test";
        let username_https = "https://_test";

        assert!(User::validate_username(username_grave).is_err());
        assert!(User::validate_username(username_discord).is_err());
        assert!(User::validate_username(username_rvlt).is_err());
        assert!(User::validate_username(username_guilded).is_err());
        assert!(User::validate_username(username_stt).is_err());
        assert!(User::validate_username(username_revolt).is_err());
        assert!(User::validate_username(username_stoat).is_err());
        assert!(User::validate_username(username_http).is_err());
        assert!(User::validate_username(username_https).is_err());
    }

    #[tokio::test]
    async fn username_sanitisation_clean() {
        let username_clean = "Test";

        let username_clean_sanitised = User::sanitise_username(username_clean).await;

        assert!(username_clean_sanitised.is_ok());
        assert_eq!(username_clean, username_clean_sanitised.unwrap());
    }

    #[tokio::test]
    async fn username_sanitisation_homoglyphs() {
        let username_homoglyphs = "𝔽𝕌Ňℕｙ";

        let username_homoglyphs_sanitised =
            User::sanitise_username(username_homoglyphs).await.unwrap();

        assert_ne!(username_homoglyphs, username_homoglyphs_sanitised);
        assert_eq!("funny", username_homoglyphs_sanitised);
    }

    #[tokio::test]
    async fn username_sanitisation_padding() {
        let username_padding = "a";

        let username = User::sanitise_username(username_padding).await.unwrap();

        assert_eq!("a_", username);
    }

    #[tokio::test]
    async fn create_user() {
        use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};
        use revolt_result::Result;

        database_test!(|db| async move {
            let mut created_clean = User::create(&db, "Test".to_string(), None, None)
                .await
                .unwrap();

            assert_eq!("Test", created_clean.username);

            created_clean
                .update_username(&db, "Test2".to_string())
                .await
                .unwrap();

            assert_eq!("Test2", created_clean.username);

            let created_invalid_result: Result<_> =
                User::create(&db, "stoat.chat".to_string(), None, None).await;

            assert!(created_invalid_result.is_err());

            let mut updated_invalid = User::create(&db, "Test".to_string(), None, None)
                .await
                .unwrap();

            let updated_invalid_update_result = updated_invalid
                .update_username(&db, "http://test".to_string())
                .await;

            assert!(updated_invalid_update_result.is_err());
        });
    }

    #[tokio::test]
    async fn remove_profile_background() {
        use crate::{FieldsUser, File, Metadata, PartialUser, UserProfile};
        use lapin::{ExchangeKind, options::ExchangeDeclareOptions, types::FieldTable};

        database_test!(|db| async move {
            let mut user = User::create(&db, "Test".to_string(), None, None)
                .await
                .unwrap();

            let background = File {
                id: "banner_id".to_string(),
                tag: "banners".to_string(),
                filename: "banner.png".to_string(),
                hash: None,
                uploaded_at: None,
                uploader_id: Some(user.id.clone()),
                used_for: None,
                deleted: None,
                reported: None,
                metadata: Metadata::Image {
                    width: 100,
                    height: 100,
                    thumbhash: None,
                    animated: None,
                },
                content_type: "image/png".to_string(),
                size: 1,
                message_id: None,
                user_id: None,
                server_id: None,
                object_id: None,
            };

            user.update(
                &db,
                PartialUser {
                    profile: Some(UserProfile {
                        background: Some(background),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();

            assert!(user.profile.as_ref().unwrap().background.is_some());

            // Removing the banner without any other field changes used to
            // send MongoDB an empty $set, which it rejects outright.
            user.update(
                &db,
                PartialUser::default(),
                vec![FieldsUser::ProfileBackground],
            )
            .await
            .unwrap();

            assert!(user.profile.as_ref().unwrap().background.is_none());
        });
    }

    #[tokio::test]
    async fn entitlement_badges_reflect_active_subscription() {
        use crate::{BotInformation, Entitlement};
        use iso8601_timestamp::{Duration, Timestamp};
        use revolt_models::v0::{EntitlementBadge, EntitlementKey, SYSTEM_USER_ID, UserIndicator};

        let now = Timestamp::now_utc();
        let future = now.checked_add(Duration::days(30)).unwrap();
        let past = Timestamp::UNIX_EPOCH;
        let since = now.checked_sub(Duration::days(90)).unwrap();

        let make_user =
            |id: String, bot: Option<BotInformation>, entitlements: Vec<Entitlement>| User {
                id,
                username: "Test".to_string(),
                discriminator: "0001".to_string(),
                display_name: None,
                pronouns: None,
                avatar: None,
                relations: None,
                badges: None,
                status: None,
                profile: None,
                flags: None,
                privileged: false,
                bot,
                ratelimit_overrides: None,
                suspended_until: None,
                last_acknowledged_policy_change: Timestamp::UNIX_EPOCH,
                entitlements: Some(entitlements),
                indicator: None,
            };

        let sub = Entitlement {
            key: EntitlementKey::UpcomingSubscription,
            expires_at: future,
            revision: 1,
            source: "test".to_string(),
            since,
            updated_at: now,
        };
        let staff = Entitlement {
            key: EntitlementKey::StoatStaff,
            expires_at: future,
            revision: 1,
            source: "test".to_string(),
            since,
            updated_at: now,
        };

        // Regular user with active UpcomingSubscription and StoatStaff only gets UpcomingSubscription badge
        let user = make_user(
            ulid::Ulid::new().to_string(),
            None,
            vec![sub.clone(), staff.clone()],
        );
        assert_eq!(
            user.entitlement_badges().await,
            vec![EntitlementBadge {
                key: EntitlementKey::UpcomingSubscription,
                since,
            }]
        );

        // Expired subscription yields no badge
        let expired_user = make_user(
            ulid::Ulid::new().to_string(),
            None,
            vec![Entitlement {
                expires_at: past,
                ..sub.clone()
            }],
        );
        assert!(expired_user.entitlement_badges().await.is_empty());

        // Bots do not receive entitlement badges
        let bot_user = make_user(
            ulid::Ulid::new().to_string(),
            Some(BotInformation {
                owner: ulid::Ulid::new().to_string(),
            }),
            vec![sub.clone()],
        );
        assert!(bot_user.entitlement_badges().await.is_empty());

        // System user does not receive entitlement badges
        let system_user = make_user(SYSTEM_USER_ID.to_string(), None, vec![sub.clone()]);
        assert!(system_user.entitlement_badges().await.is_empty());

        let indicator = Some(UserIndicator::Fiddling);

        let mut user = make_user(ulid::Ulid::new().to_string(), None, vec![sub.clone()]);
        user.indicator = indicator;
        assert_eq!(user.visible_indicator().await, indicator);

        let mut expired_user = make_user(
            ulid::Ulid::new().to_string(),
            None,
            vec![Entitlement {
                expires_at: past,
                ..sub
            }],
        );
        expired_user.indicator = indicator;
        assert_eq!(expired_user.visible_indicator().await, None);

        let mut bot_user = make_user(
            ulid::Ulid::new().to_string(),
            Some(BotInformation {
                owner: ulid::Ulid::new().to_string(),
            }),
            vec![],
        );
        bot_user.indicator = indicator;
        assert_eq!(bot_user.visible_indicator().await, indicator);
    }
}
