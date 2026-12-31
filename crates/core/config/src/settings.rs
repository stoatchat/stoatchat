#[cfg(feature = "test")]
use std::sync::OnceLock;
use std::{collections::HashMap, path::Path, sync::LazyLock};

use cached::proc_macro::cached;
use config::{Config, Environment, File, FileFormat};
use futures_locks::RwLock;
use revolt_optional_struct::OptionalStruct;
use serde::Deserialize;

/// Paths to search for configuration
static CONFIG_SEARCH_PATHS: [&str; 3] = [
    // current working directory
    "Revolt.toml",
    // current working directory - overrides file
    "Revolt.overrides.toml",
    // root directory, for Docker containers
    "/Revolt.toml",
];

/// Path to search for test overrides
static TEST_OVERRIDE_PATH: &str = "Revolt.test-overrides.toml";

/// Configuration builder
static CONFIG_BUILDER: LazyLock<RwLock<Config>> = LazyLock::new(|| {
    RwLock::new({
        let mut builder = Config::builder().add_source(File::from_str(
            include_str!("../Revolt.toml"),
            FileFormat::Toml,
        ));

        let cwd = std::env::current_dir().unwrap();
        let mut search_path: Option<&Path> = Some(&cwd);
        let mut found_config_file = false;

        while let Some(path) = search_path {
            for config_path in CONFIG_SEARCH_PATHS {
                let config_path = path.join(config_path);
                if config_path.exists() {
                    if let Err(err) = std::fs::File::open(&config_path) {
                        panic!(
                            "Configuration file {} exists but could not be read: {err}",
                            config_path.display()
                        );
                    }

                    found_config_file = true;
                    builder = builder
                        .add_source(File::new(config_path.to_str().unwrap(), FileFormat::Toml));
                }
            }

            search_path = path.parent();
        }

        // Logging is usually not set up yet at this point, so print directly to stderr
        if !found_config_file && !std::env::vars().any(|(key, _)| key.starts_with("REVOLT__")) {
            eprintln!(
                "WARNING: No configuration file found!\n\
                 Looked for Revolt.toml and Revolt.overrides.toml in {} and its parent\n\
                 directories, and for /Revolt.toml, and no REVOLT__* environment variables are set.\n\
                 Falling back to the built-in defaults, which expect the self-hosted Docker setup\n\
                 (MongoDB at `mongodb://database`, Redis at `redis://redis/`).\n\
                 Create a Revolt.toml (or Revolt.overrides.toml) to configure your environment.",
                cwd.display()
            );
        }

        if std::env::var("TEST_DB").is_ok() {
            builder = builder.add_source(File::from_str(
                include_str!("../Revolt.test.toml"),
                FileFormat::Toml,
            ));

            // recursively search upwards for an overrides file (if there is one)
            if let Ok(cwd) = std::env::current_dir() {
                let mut path = Some(cwd.as_path());
                while let Some(current_path) = path {
                    let target_path = current_path.join(TEST_OVERRIDE_PATH);
                    if target_path.exists() {
                        builder = builder
                            .add_source(File::new(target_path.to_str().unwrap(), FileFormat::Toml));
                    }

                    path = current_path.parent();
                }
            }
        }

        builder = builder.add_source(Environment::with_prefix("REVOLT").separator("__"));

        builder
            .build()
            .unwrap_or_else(|err| panic!("Failed to load configuration: {err}"))
    })
});

#[derive(Deserialize, Debug, Clone)]
pub struct Database {
    pub mongodb: String,
    pub redis: String,
    pub redis_pubsub: Option<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct RabbitQueues {
    pub acks: String,
    pub events: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Rabbit {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub default_exchange: String,
    pub queues: RabbitQueues,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Hosts {
    pub app: String,
    pub api: String,
    pub events: String,
    pub autumn: String,
    pub january: String,
    pub livekit: HashMap<String, String>,
    pub assets: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiRegistration {
    pub invite_only: bool,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiSmtp {
    pub host: String,
    pub username: String,
    pub password: String,
    pub from_address: String,
    pub reply_to: Option<String>,
    pub port: Option<i32>,
    pub use_tls: Option<bool>,
    pub use_starttls: Option<bool>,
    pub expiry: EmailExpiry,
}

/// Email expiration config
#[derive(Deserialize, Debug, Clone)]
pub struct EmailExpiry {
    /// How long email verification codes should last for (in seconds)
    pub expire_verification: i64,
    /// How long password reset codes should last for (in seconds)
    pub expire_password_reset: i64,
    /// How long account deletion codes should last for (in seconds)
    pub expire_account_deletion: i64,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PushVapid {
    pub queue: String,
    pub private_key: String,
    pub public_key: String,
    /// Push service hosts we will deliver to, a leading `*.` matches subdomains
    pub allowed_hosts: Vec<String>,
}

impl PushVapid {
    /// Whether an endpoint is an https URL on an allowed push service
    pub fn is_allowed_endpoint(&self, endpoint: &str) -> bool {
        let Ok(url) = url::Url::parse(endpoint) else {
            return false;
        };

        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return false;
        }

        let Some(url::Host::Domain(host)) = url.host() else {
            return false;
        };

        self.allowed_hosts
            .iter()
            .any(|allowed| match allowed.strip_prefix("*.") {
                Some(suffix) => host
                    .strip_suffix(suffix)
                    .is_some_and(|rest| rest.ends_with('.')),
                None => host == allowed,
            })
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct PushFcm {
    pub queue: String,
    pub key_type: String,
    pub project_id: String,
    pub private_key_id: String,
    pub private_key: String,
    pub client_email: String,
    pub client_id: String,
    pub auth_uri: String,
    pub token_uri: String,
    pub auth_provider_x509_cert_url: String,
    pub client_x509_cert_url: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct PushApn {
    pub queue: String,
    pub sandbox: bool,
    pub pkcs8: String,
    pub key_id: String,
    pub team_id: String,
    pub topic: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiSecurityCaptcha {
    pub hcaptcha_key: String,
    pub hcaptcha_sitekey: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiSecurityShield {
    pub host: String,
    pub key: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiSecurity {
    pub shield: ApiSecurityShield,
    pub captcha: ApiSecurityCaptcha,
    pub trust_cloudflare: bool,
    pub easypwned: String,
    pub tenor_key: String,
    pub admin_keys: Vec<String>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiWorkers {
    pub max_concurrent_connections: usize,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiLiveKit {
    pub call_ring_duration: usize,
    pub nodes: HashMap<String, LiveKitNode>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LiveKitNode {
    pub url: String,
    pub lat: f64,
    pub lon: f64,
    pub key: String,
    pub secret: String,

    // whether to hide the node in the nodes list
    #[serde(default)]
    pub private: bool,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiUsers {
    pub early_adopter_cutoff: Option<u64>,
    pub min_username_length: usize,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiAuditLogs {
    /// How long audit log entries last before being removed, in seconds
    pub expires_after: u64,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct ApiEntitlements {
    /// Issuers allowed to set entitlements, mapped to their accepted secrets
    ///
    /// More than one secret per issuer allows rotation without downtime.
    #[serde(default)]
    pub issuers: HashMap<String, Vec<String>>,

    /// Topic exchange that account lifecycle events are published to
    ///
    /// Unset by default, e.g. publish nothing
    #[serde(default)]
    pub account_events_exchange: Option<String>,

    /// Entitlement keys (ULIDs) granted to every user without expiry
    ///
    /// Empty by default, e.g. grant nothing
    #[serde(default)]
    pub grant_to_everyone: Vec<String>,
}

pub type Ratelimit = (u32, u32);

#[derive(Deserialize, Debug, Clone)]
pub struct ApiRatelimitOverride {
    pub key: String,
    pub overrides: HashMap<String, Ratelimit>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct ApiRatelimits {
    /// Ratelimit used for buckets with no entry in `defaults`
    pub fallback: Ratelimit,
    pub defaults: HashMap<String, Ratelimit>,
    #[serde(default, rename = "override")]
    pub overrides: Vec<ApiRatelimitOverride>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Api {
    pub registration: ApiRegistration,
    pub smtp: ApiSmtp,
    pub security: ApiSecurity,
    pub workers: ApiWorkers,
    pub livekit: ApiLiveKit,
    pub users: ApiUsers,
    pub audit_logs: ApiAuditLogs,
    pub ratelimits: ApiRatelimits,
    #[serde(default)]
    pub entitlements: ApiEntitlements,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Pushd {
    pub production: bool,
    pub exchange: String,
    pub mass_mention_chunk_size: usize,
    pub render_cache_time: usize,

    // Queues
    pub message_queue: String,
    pub mass_mention_queue: String,
    pub dm_call_queue: String,
    pub fr_accepted_queue: String,
    pub fr_received_queue: String,
    pub generic_queue: String,
    pub system_notice_queue: String,
    pub ack_queue: String,

    pub vapid: PushVapid,
    pub fcm: PushFcm,
    pub apn: PushApn,
}

impl Pushd {
    fn get_routing_key(&self, key: String) -> String {
        match self.production {
            true => key + "-prd",
            false => key + "-tst",
        }
    }

    pub fn get_ack_routing_key(&self) -> String {
        self.get_routing_key(self.ack_queue.clone())
    }

    pub fn get_message_routing_key(&self) -> String {
        self.get_routing_key(self.message_queue.clone())
    }

    pub fn get_mass_mention_routing_key(&self) -> String {
        self.get_routing_key(self.mass_mention_queue.clone())
    }

    pub fn get_dm_call_routing_key(&self) -> String {
        self.get_routing_key(self.dm_call_queue.clone())
    }

    pub fn get_fr_accepted_routing_key(&self) -> String {
        self.get_routing_key(self.fr_accepted_queue.clone())
    }

    pub fn get_fr_received_routing_key(&self) -> String {
        self.get_routing_key(self.fr_received_queue.clone())
    }

    pub fn get_generic_routing_key(&self) -> String {
        self.get_routing_key(self.generic_queue.clone())
    }

    pub fn get_system_notice_routing_key(&self) -> String {
        self.get_routing_key(self.system_notice_queue.clone())
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct January {
    pub blocked_domains: Vec<String>,
    #[serde(default = "default_instagram_embed_proxies")]
    pub instagram_embed_proxies: Vec<String>,
}

fn default_instagram_embed_proxies() -> Vec<String> {
    vec![
        "https://eeinstagram.com".to_string(),
        "https://uuinstagram.com".to_string(),
    ]
}

#[derive(Deserialize, Debug, Clone)]
pub struct FilesLimit {
    pub min_file_size: usize,
    pub min_resolution: [usize; 2],
    pub max_mega_pixels: usize,
    pub max_pixel_side: usize,
}

#[derive(Deserialize, Debug, Clone)]
pub struct FilesS3 {
    pub endpoint: String,
    pub path_style_buckets: bool,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub default_bucket: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Files {
    pub encryption_key: String,
    pub webp_quality: f32,
    pub blocked_mime_types: Vec<String>,
    pub clamd_host: String,
    pub scan_mime_types: Vec<String>,

    pub limit: FilesLimit,
    pub preview: HashMap<String, [usize; 2]>,
    pub s3: FilesS3,
}

#[derive(Deserialize, Debug, Clone)]
pub struct GlobalLimits {
    pub group_size: usize,
    pub message_embeds: usize,
    pub message_replies: usize,
    pub message_reactions: usize,
    pub server_emoji: usize,
    pub server_roles: usize,
    pub server_channels: usize,

    pub new_user_hours: usize,

    pub body_limit_size: usize,

    pub restrict_server_creation: Vec<String>,

    pub max_invite_duration_days: usize,

    pub all_messages_notifications_max_server_size: usize,
}

#[derive(OptionalStruct, Deserialize, Debug, Clone)]
#[optional_derive(Deserialize, Debug, Clone, Default)]
#[optional_name = "PartialFeaturesLimits"]
pub struct FeaturesLimits {
    pub outgoing_friend_requests: usize,

    pub bots: usize,
    pub message_length: usize,
    pub message_attachments: usize,
    pub servers: usize,
    pub voice_quality: u32,
    pub video: bool,
    pub video_resolution: [u32; 2],
    pub video_aspect_ratio: [f32; 2],

    pub file_upload_size_limit: HashMap<String, usize>,
}

/// Picks the most generous override value, or `base` when no override sets one
fn most_generous<T: Copy>(
    base: T,
    values: impl Iterator<Item = T>,
    pick: impl Fn(T, T) -> T,
) -> T {
    values.reduce(pick).unwrap_or(base)
}

impl FeaturesLimits {
    /// Unset fields keep the base value; set fields take the most generous override
    pub fn with_overrides(&self, overrides: &[&PartialFeaturesLimits]) -> FeaturesLimits {
        macro_rules! pick {
            ($field:ident, $pick:expr) => {
                most_generous(
                    self.$field,
                    overrides.iter().filter_map(|o| o.$field),
                    $pick,
                )
            };
        }

        let mut file_upload_size_limit = self.file_upload_size_limit.clone();
        let mut overridden: HashMap<&str, usize> = HashMap::new();
        for (tag, &size) in overrides
            .iter()
            .filter_map(|o| o.file_upload_size_limit.as_ref())
            .flatten()
        {
            overridden
                .entry(tag)
                .and_modify(|max| *max = (*max).max(size))
                .or_insert(size);
        }
        for (tag, size) in overridden {
            file_upload_size_limit.insert(tag.to_string(), size);
        }

        FeaturesLimits {
            outgoing_friend_requests: pick!(outgoing_friend_requests, usize::max),
            bots: pick!(bots, usize::max),
            message_length: pick!(message_length, usize::max),
            message_attachments: pick!(message_attachments, usize::max),
            servers: pick!(servers, usize::max),
            voice_quality: pick!(voice_quality, u32::max),
            video: pick!(video, |a, b| a || b),
            video_resolution: pick!(video_resolution, |a, b| [a[0].max(b[0]), a[1].max(b[1])]),
            video_aspect_ratio: pick!(video_aspect_ratio, |a, b| [
                a[0].min(b[0]),
                a[1].max(b[1])
            ]),
            file_upload_size_limit,
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct FeaturesLimitsCollection {
    pub global: GlobalLimits,

    pub new_user: FeaturesLimits,
    pub default: FeaturesLimits,

    /// Per-entitlement overrides of `new_user`/`default`, keyed by entitlement ULID
    #[serde(default)]
    pub entitlement: HashMap<String, PartialFeaturesLimits>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct LegalLinks {
    /// Terms of Service URL
    pub terms_of_service: String,
    /// Privacy Policy URL
    pub privacy_policy: String,
    /// Guidelines URL
    pub guidelines: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct FeaturesAdvanced {
    #[serde(default)]
    pub process_message_delay_limit: u16,
    #[serde(default)]
    pub seen_events_cache_size: u32,
}

impl Default for FeaturesAdvanced {
    fn default() -> Self {
        Self {
            process_message_delay_limit: 5,
            seen_events_cache_size: 20,
        }
    }
}

#[derive(Deserialize, Debug, Clone)]
pub struct Features {
    pub limits: FeaturesLimitsCollection,
    pub legal_links: LegalLinks,
    pub webhooks_enabled: bool,
    pub mass_mentions_send_notifications: bool,
    pub mass_mentions_enabled: bool,

    #[serde(default)]
    pub advanced: FeaturesAdvanced,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Sentry {
    pub api: String,
    pub events: String,
    pub voice_ingress: String,
    pub files: String,
    pub proxy: String,
    pub pushd: String,
    pub crond: String,
    pub gifbox: String,
}

#[derive(Deserialize, Debug, Clone)]
pub struct Settings {
    pub database: Database,
    pub rabbit: Rabbit,
    pub hosts: Hosts,
    pub api: Api,
    pub pushd: Pushd,
    pub january: January,
    pub files: Files,
    pub features: Features,
    pub sentry: Sentry,
    pub production: bool,
    pub environment: String,
    pub disable_events_dont_use: bool,
}

impl Settings {
    pub fn preflight_checks(&self) {
        if self.api.smtp.host.is_empty() {
            log::warn!("No SMTP settings specified! Remember to configure email.");
        }

        if self.api.security.captcha.hcaptcha_key.is_empty() {
            log::warn!("No Captcha key specified! Remember to add hCaptcha key.");
        }
    }
}

pub async fn init() {
    println!(
        ":: Revolt Configuration ::\n\x1b[32m{:?}\x1b[0m",
        config().await
    );
}

pub async fn read() -> Config {
    CONFIG_BUILDER.read().await.clone()
}

pub async fn config_no_cache() -> Settings {
    let mut config = read()
        .await
        .try_deserialize::<Settings>()
        .unwrap_or_else(|err| panic!("Invalid configuration: {err}"));

    // inject REDIS_URI for redis-kiss library
    if std::env::var("REDIS_URI").is_err() {
        unsafe {
            std::env::set_var("REDIS_URI", config.database.redis.clone());
        }
    }

    // auto-detect production nodes
    if config.hosts.api.contains("https")
        && (config.hosts.api.contains("revolt.chat") || config.hosts.api.contains("stoat.chat"))
    {
        config.production = true;
    }

    config
}

#[cached(time = 30)]
pub async fn config() -> Settings {
    #[cfg(feature = "test")]
    if let Some(overwrites) = CONFIG_OVERWRITES.get() {
        return overwrites.clone();
    }

    config_no_cache().await
}

#[cfg(feature = "test")]
static CONFIG_OVERWRITES: OnceLock<Settings> = OnceLock::new();

/// Modify the config values for a test, this can only be called once
///
/// This will also fail if two or more tests are running in the same process and both try to modify the config,
/// This could happen if tests where run under `cargo test` instead of `nextest`.
#[cfg(feature = "test")]
pub async fn overwrite_config(f: impl FnOnce(&mut Settings)) {
    let mut config = config_no_cache().await;

    f(&mut config);

    CONFIG_OVERWRITES.set(config).expect(
        "Cannot overwrite config multiple times, make sure you are running tests through nextest.",
    );
}

#[cfg(feature = "test")]
#[cfg(test)]
mod tests {
    use super::init;

    #[tokio::test]
    async fn it_works() {
        init().await;
    }

    #[tokio::test]
    async fn parses_ratelimits() {
        let config = super::config().await;
        let ratelimits = config.api.ratelimits;

        assert_eq!(ratelimits.defaults.get("users/patch"), Some(&(2, 15)));
        assert_eq!(ratelimits.defaults.get("channels/<id>/post"), Some(&(7, 7)));
        assert_eq!(ratelimits.fallback, (10, 10));
        assert!(ratelimits.overrides.is_empty());
    }

    #[test]
    fn parses_ratelimit_overrides() {
        use config::{Config, File, FileFormat};

        let ratelimits: super::ApiRatelimits = Config::builder()
            .add_source(File::from_str(
                r#"
                fallback = [10, 10]

                [defaults]
                "servers/<server>/mod" = [30, 10]

                [[override]]
                key = "MOD_BOT"
                overrides = { "servers/<server>/mod" = [60, 10] }
                "#,
                FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();

        assert_eq!(ratelimits.overrides.len(), 1);
        assert_eq!(ratelimits.overrides[0].key, "MOD_BOT");
        assert_eq!(
            ratelimits.overrides[0]
                .overrides
                .get("servers/<server>/mod"),
            Some(&(60, 10))
        );
    }

    #[test]
    fn parses_january_instagram_embed_proxies() {
        use config::{Config, File, FileFormat};

        let defaulted: super::January = Config::builder()
            .add_source(File::from_str(
                r#"
                blocked_domains = []
                "#,
                FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();
        assert_eq!(
            defaulted.instagram_embed_proxies,
            vec!["https://eeinstagram.com", "https://uuinstagram.com"]
        );

        let custom: super::January = Config::builder()
            .add_source(File::from_str(
                r#"
                blocked_domains = []
                instagram_embed_proxies = ["https://proxy1.example", "https://proxy2.example"]
                "#,
                FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();
        assert_eq!(
            custom.instagram_embed_proxies,
            vec!["https://proxy1.example", "https://proxy2.example"]
        );

        let disabled: super::January = Config::builder()
            .add_source(File::from_str(
                r#"
                blocked_domains = []
                instagram_embed_proxies = []
                "#,
                FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();
        assert!(disabled.instagram_embed_proxies.is_empty());
    }

    fn base_limits() -> super::FeaturesLimits {
        super::FeaturesLimits {
            outgoing_friend_requests: 10,
            bots: 5,
            message_length: 2000,
            message_attachments: 5,
            servers: 100,
            voice_quality: 16000,
            video: false,
            video_resolution: [1280, 720],
            video_aspect_ratio: [0.3, 2.5],
            file_upload_size_limit: [("attachments", 20), ("avatars", 4)]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        }
    }

    #[test]
    fn parses_entitlement_limits() {
        use config::{Config, File, FileFormat};
        use std::collections::HashMap;

        let limits: HashMap<String, super::PartialFeaturesLimits> = Config::builder()
            .add_source(File::from_str(
                r#"
                [01M4RAYY7V89HXNNNJNN7003CE]
                message_length = 4000

                [01M9VFJ37S00000000000ST0AT.file_upload_size_limit]
                attachments = 50
                "#,
                FileFormat::Toml,
            ))
            .build()
            .unwrap()
            .try_deserialize()
            .unwrap();

        let message_only = &limits["01M4RAYY7V89HXNNNJNN7003CE"];
        assert_eq!(message_only.message_length, Some(4000));
        assert_eq!(message_only.bots, None);
        assert!(message_only.file_upload_size_limit.is_none());

        let uploads_only = &limits["01M9VFJ37S00000000000ST0AT"];
        assert_eq!(uploads_only.message_length, None);
        assert_eq!(
            uploads_only.file_upload_size_limit.as_ref().unwrap().get("attachments"),
            Some(&50)
        );
    }

    #[test]
    fn with_overrides_keeps_unset_fields() {
        let base = base_limits();
        let partial = super::PartialFeaturesLimits {
            message_length: Some(4000),
            ..Default::default()
        };

        let limits = base.with_overrides(&[&partial]);
        assert_eq!(limits.message_length, 4000);
        assert_eq!(limits.bots, base.bots);
        assert_eq!(limits.video_resolution, base.video_resolution);
        assert_eq!(limits.file_upload_size_limit, base.file_upload_size_limit);
    }

    #[test]
    fn with_overrides_merges_upload_sizes_per_tag() {
        let partial = super::PartialFeaturesLimits {
            file_upload_size_limit: Some([("attachments".to_string(), 50)].into()),
            ..Default::default()
        };

        let limits = base_limits().with_overrides(&[&partial]);
        assert_eq!(limits.file_upload_size_limit["attachments"], 50);
        assert_eq!(limits.file_upload_size_limit["avatars"], 4);
    }

    #[test]
    fn with_overrides_picks_most_generous() {
        let a = super::PartialFeaturesLimits {
            bots: Some(8),
            video: Some(false),
            video_resolution: Some([1920, 720]),
            video_aspect_ratio: Some([0.2, 2.0]),
            file_upload_size_limit: Some([("attachments".to_string(), 50)].into()),
            ..Default::default()
        };
        let b = super::PartialFeaturesLimits {
            bots: Some(12),
            video: Some(true),
            video_resolution: Some([1280, 1080]),
            video_aspect_ratio: Some([0.4, 3.0]),
            file_upload_size_limit: Some([("attachments".to_string(), 30)].into()),
            ..Default::default()
        };

        for limits in [
            base_limits().with_overrides(&[&a, &b]),
            base_limits().with_overrides(&[&b, &a]),
        ] {
            assert_eq!(limits.bots, 12);
            assert!(limits.video);
            assert_eq!(limits.video_resolution, [1920, 1080]);
            assert_eq!(limits.video_aspect_ratio, [0.2, 3.0]);
            assert_eq!(limits.file_upload_size_limit["attachments"], 50);
        }
    }

    #[test]
    fn with_overrides_can_lower_limits() {
        let partial = super::PartialFeaturesLimits {
            servers: Some(10),
            ..Default::default()
        };

        assert_eq!(base_limits().with_overrides(&[&partial]).servers, 10);
    }
}
