use iso8601_timestamp::Timestamp;

/// Define entitlement keys.
///
/// Generates the enum, `ALL`, `id()`, and `slug()`.
macro_rules! entitlement_keys {
    ( $( $(#[$meta:meta])* $variant:ident = $id:literal, $slug:literal; )+ ) => {
        auto_derived!(
            /// Entitlement key
            ///
            /// Each key is identified by a fixed ULID that must be consistent everywhere.
            #[derive(Copy, Hash)]
            pub enum EntitlementKey {
                $(
                    $(#[$meta])*
                    #[cfg_attr(feature = "serde", serde(rename = $id))]
                    $variant,
                )+
            }
        );

        impl EntitlementKey {
            /// All known entitlement keys
            pub const ALL: &'static [EntitlementKey] = &[$(EntitlementKey::$variant),+];

            /// ULID identifying this key
            pub const fn id(&self) -> &'static str {
                match self {
                    $(EntitlementKey::$variant => $id,)+
                }
            }

            /// Human-readable name for logs
            pub const fn slug(&self) -> &'static str {
                match self {
                    $(EntitlementKey::$variant => $slug,)+
                }
            }
        }
    };
}

entitlement_keys! {
    /// UpcomingSubscription
    UpcomingSubscription = "01M4RAYY7V89HXNNNJNN7003CE", "upcoming_subscription";
    /// Stoat Staff
    StoatStaff = "01M9VFJ37S00000000000ST0AT", "stoat_staff";
}

auto_derived!(
    /// Entitlement held by a user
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
        ///
        /// Carries across lapses the issuer considers short, so it can be
        /// earlier than the access running now.
        pub since: Timestamp,
    }

    /// Public badge derived from an active entitlement
    pub struct EntitlementBadge {
        /// Entitlement key
        pub key: EntitlementKey,
        /// Start of the holder's current streak of access
        pub since: Timestamp,
    }

    /// Set an entitlement
    pub struct DataSetEntitlement {
        /// Time at which this entitlement stops granting access
        ///
        /// A time in the past revokes the entitlement.
        pub expires_at: Timestamp,
        /// Revision of this entitlement
        ///
        /// Ignored unless greater than the stored revision.
        pub revision: i64,
        /// Start of the holder's current streak of access
        pub since: Timestamp,
    }
);

impl EntitlementKey {
    /// Look up a key by its ULID
    pub fn from_id(id: &str) -> Option<EntitlementKey> {
        EntitlementKey::ALL
            .iter()
            .find(|key| key.id() == id)
            .copied()
    }

    /// Whether this entitlement grants a public badge on the user's profile
    pub const fn has_badge(&self) -> bool {
        matches!(self, EntitlementKey::UpcomingSubscription)
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    use super::EntitlementKey;

    #[test]
    fn id_matches_serialised_form() {
        for key in EntitlementKey::ALL {
            assert_eq!(
                serde_json::to_value(key).unwrap(),
                serde_json::Value::String(key.id().to_string())
            );
            assert_eq!(EntitlementKey::from_id(key.id()), Some(*key));
        }
    }

    #[test]
    fn subscription_entitlement_grants_badge() {
        assert!(EntitlementKey::UpcomingSubscription.has_badge());
        assert!(!EntitlementKey::StoatStaff.has_badge());
    }
}
