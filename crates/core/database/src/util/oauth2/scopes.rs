use std::{marker::PhantomData, ops::Deref};

use crate::{Account, User};

/// A user guard which accepts OAuth requests as well as regular user/bot requests.
///
/// When an OAuth token is used, the scope must be present on it.
pub struct ScopedUser<Scope> {
    user: User,
    _scope: PhantomData<fn() -> Scope>,
}

impl<Scope> ScopedUser<Scope> {
    pub(crate) fn new(user: User) -> Self {
        ScopedUser {
            user,
            _scope: PhantomData,
        }
    }

    /// Take the authenticated user
    pub fn into_inner(self) -> User {
        self.user
    }
}

impl<Scope> Deref for ScopedUser<Scope> {
    type Target = User;

    fn deref(&self) -> &User {
        &self.user
    }
}

/// An Account guard which accepts OAuth requests as well as regular user requests.
///
/// When an OAuth token is used, the scope must be present on it.
pub struct ScopedAccount<Scope> {
    account: Account,
    _scope: PhantomData<fn() -> Scope>,
}

impl<Scope> ScopedAccount<Scope> {
    pub(crate) fn new(account: Account) -> Self {
        ScopedAccount {
            account,
            _scope: PhantomData,
        }
    }

    /// Take the authenticated account
    pub fn into_inner(self) -> Account {
        self.account
    }
}

impl<Scope> Deref for ScopedAccount<Scope> {
    type Target = Account;

    fn deref(&self) -> &Account {
        &self.account
    }
}

pub trait OAuth2Scope {
    const MODEL: revolt_models::v0::OAuth2Scope;
}

macro_rules! define_oauth2_scope {
    ($struct_name:ident) => {
        pub struct $struct_name;

        impl OAuth2Scope for $struct_name {
            const MODEL: revolt_models::v0::OAuth2Scope =
                revolt_models::v0::OAuth2Scope::$struct_name;
        }
    };
}

// This must match the OAuth2Scope enum
// TODO: automatically sync this
define_oauth2_scope!(ReadIdentify);
define_oauth2_scope!(ReadServers);
define_oauth2_scope!(WriteFiles);
define_oauth2_scope!(Events);
define_oauth2_scope!(Full);
