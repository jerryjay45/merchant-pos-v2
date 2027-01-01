//! Every operation that crosses the network, listed once. The list makes both the till's side and
//! the server's, so they can't disagree about what is sent.

use pos_core::{
    Business, BusinessDetails, BusinessInfo, ConfigRepository, DrawerRepository, QuickKeyRepository, Role, SessionRepository, Shift,
    ShiftRepository, StorageError, User, UserAdminRepository, UserEdit, UserRecord, UserRepository,
};
use pos_db::{report::SessionRecord, ConfigStore, UsersStore};
use serde_json::Value;

use crate::{client::Remote, server::Stores};

/// How an argument that arrived is handed on to the real method.
trait Lend<'a, T> {
    fn lend(&'a self) -> T;
}
impl<'a, T: Copy> Lend<'a, T> for T {
    fn lend(&'a self) -> T {
        *self
    }
}
impl<'a> Lend<'a, &'a str> for String {
    fn lend(&'a self) -> &'a str {
        self
    }
}
impl<'a, T> Lend<'a, &'a [T]> for Vec<T> {
    fn lend(&'a self) -> &'a [T] {
        self
    }
}
impl<'a> Lend<'a, &'a UserEdit> for UserEdit {
    fn lend(&'a self) -> &'a UserEdit {
        self
    }
}
impl<'a> Lend<'a, &'a BusinessInfo> for BusinessInfo {
    fn lend(&'a self) -> &'a BusinessInfo {
        self
    }
}
impl<'a> Lend<'a, &'a BusinessDetails> for BusinessDetails {
    fn lend(&'a self) -> &'a BusinessDetails {
        self
    }
}

/// An operation's error as it travels, and what to say when the server can't be reached.
trait Failure: Sized {
    fn wire(self) -> String;
    fn read(text: String) -> Self;
}
impl Failure for StorageError {
    fn wire(self) -> String {
        self.0
    }
    fn read(text: String) -> Self {
        StorageError(text)
    }
}
impl Failure for String {
    fn wire(self) -> String {
        self
    }
    fn read(text: String) -> Self {
        text
    }
}

macro_rules! calls {
    ($($store:ident { $($trait:ident {
        $(fn $method:ident($($arg:ident: $ty:ty = $owned:ty),*) -> Result<$ok:ty, $err:ty>;)*
    })* })*) => {
        /// The server's side: run the named operation on the real stores.
        pub(crate) fn answer(stores: &Stores, name: &str, args: Value) -> Result<Result<Value, String>, String> {
            $($($(
                if name == concat!(stringify!($trait), ".", stringify!($method)) {
                    let ($($arg,)*): ($($owned,)*) = arguments(args)?;
                    let done = $trait::$method(&*stores.$store $(, Lend::<$ty>::lend(&$arg))*);
                    return Ok(match done {
                        Ok(v) => Ok(serde_json::to_value(v).map_err(|e| e.to_string())?),
                        Err(e) => Err(Failure::wire(e)),
                    });
                }
            )*)*)*
            // not a Result, so it is listed here
            if name == "UsersStore.full_name" {
                let (id,): (Option<i64>,) = arguments(args)?;
                return Ok(Ok(Value::String(stores.users.full_name(id))));
            }
            Err(format!("The server doesn't know how to {name}. Update both PCs to the same version."))
        }

        calls!(@client $($($trait { $(fn $method($($arg: $ty),*) -> Result<$ok, $err>;)* })*)*);
    };
    (@client $($trait:ident { $(fn $method:ident($($arg:ident: $ty:ty),*) -> Result<$ok:ty, $err:ty>;)* })*) => {
        $(calls!(@impl $trait { $(fn $method($($arg: $ty),*) -> Result<$ok, $err>;)* });)*
    };
    // UsersStore has one extra method that the list can't express
    (@impl UsersStore { $(fn $method:ident($($arg:ident: $ty:ty),*) -> Result<$ok:ty, $err:ty>;)* }) => {
        impl UsersStore for Remote {
            $(calls!(@method UsersStore $method($($arg: $ty),*) -> Result<$ok, $err>);)*
            fn full_name(&self, user_id: Option<i64>) -> String {
                self.call("UsersStore.full_name", &(user_id,)).ok().and_then(Result::ok).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
            }
        }
    };
    (@impl $trait:ident { $(fn $method:ident($($arg:ident: $ty:ty),*) -> Result<$ok:ty, $err:ty>;)* }) => {
        impl $trait for Remote {
            $(calls!(@method $trait $method($($arg: $ty),*) -> Result<$ok, $err>);)*
        }
    };
    (@method $trait:ident $method:ident($($arg:ident: $ty:ty),*) -> Result<$ok:ty, $err:ty>) => {
        fn $method(&self $(, $arg: $ty)*) -> Result<$ok, $err> {
            match self.call(concat!(stringify!($trait), ".", stringify!($method)), &($($arg,)*)) {
                Ok(Ok(value)) => serde_json::from_value(value).map_err(|e| <$err as Failure>::read(e.to_string())),
                Ok(Err(refused)) => Err(<$err as Failure>::read(refused)),
                Err(lost) => Err(<$err as Failure>::read(lost)),
            }
        }
    };
}

fn arguments<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, String> {
    // no arguments travel as null
    serde_json::from_value(args).map_err(|e| format!("The server couldn't read the request: {e}"))
}

calls! {
    config {
        ConfigRepository {
            fn get(key: &str = String) -> Result<Option<String>, StorageError>;
            fn set(key: &str = String, value: &str = String) -> Result<(), StorageError>;
            fn set_many(pairs: &[(String, String)] = Vec<(String, String)>) -> Result<(), StorageError>;
            fn business() -> Result<Business, StorageError>;
            fn business_details() -> Result<BusinessDetails, StorageError>;
            fn save_business_details(details: &BusinessDetails = BusinessDetails) -> Result<(), StorageError>;
            fn apply_setup(business: &BusinessInfo = BusinessInfo, settings: &[(String, String)] = Vec<(String, String)>) -> Result<(), StorageError>;
        }
        QuickKeyRepository {
            fn quick_key_ids() -> Result<Vec<Option<i64>>, StorageError>;
            fn save_quick_key_ids(ids: &[Option<i64>] = Vec<Option<i64>>) -> Result<(), StorageError>;
        }
    }
    users {
        UserRepository {
            fn find_by_username(username: &str = String) -> Result<Option<UserRecord>, StorageError>;
            fn user_count() -> Result<u64, StorageError>;
            fn manager_count() -> Result<u64, StorageError>;
            fn insert_user(full_name: &str = String, username: &str = String, password_hash: &str = String, role: Role = Role) -> Result<i64, StorageError>;
            fn full_names(ids: &[i64] = Vec<i64>) -> Result<Vec<(i64, String)>, StorageError>;
        }
        UserAdminRepository {
            fn list_users() -> Result<Vec<User>, StorageError>;
            fn get_user(id: i64 = i64) -> Result<Option<User>, StorageError>;
            fn add_user(full_name: &str = String, username: &str = String, password_hash: &str = String, role: Role = Role, active: bool = bool) -> Result<i64, StorageError>;
            fn update_user(id: i64 = i64, edit: &UserEdit = UserEdit) -> Result<bool, StorageError>;
            fn count_active_managers(exclude_id: Option<i64> = Option<i64>) -> Result<u64, StorageError>;
            fn history_of(id: i64 = i64) -> Result<Vec<String>, StorageError>;
            fn delete_user(id: i64 = i64) -> Result<bool, StorageError>;
        }
        SessionRepository {
            fn has_open_session(user_id: i64 = i64) -> Result<bool, StorageError>;
        }
        ShiftRepository {
            fn open_shift(user_id: i64 = i64) -> Result<Option<i64>, StorageError>;
            fn start_shift(user_id: i64 = i64, float_cents: i64 = i64) -> Result<i64, StorageError>;
            fn add_shift_sales(session_id: i64 = i64, cents: i64 = i64) -> Result<(), StorageError>;
        }
        DrawerRepository {
            fn shift_state(session_id: i64 = i64) -> Result<Shift, StorageError>;
            fn confirm_float(session_id: i64 = i64) -> Result<(), StorageError>;
            fn set_float(session_id: i64 = i64, cents: i64 = i64, by: i64 = i64) -> Result<(), StorageError>;
            fn close_shift(session_id: i64 = i64, total_sales: i64 = i64, by: i64 = i64) -> Result<bool, StorageError>;
            fn set_cashier_count(session_id: i64 = i64, cents: i64 = i64, cashier: i64 = i64) -> Result<(), StorageError>;
            fn set_count(session_id: i64 = i64, cents: i64 = i64, by: i64 = i64) -> Result<(), StorageError>;
            fn cash_removed(session_id: i64 = i64) -> Result<(i64, i64), StorageError>;
        }
        UsersStore {
            fn open_session(user_id: i64 = i64) -> Result<(), StorageError>;
            fn session_record(session_id: i64 = i64) -> Result<SessionRecord, StorageError>;
            fn add_paid_out(session_id: i64 = i64, cents: i64 = i64, reason: &str = String, safe_drop: bool = bool, by: i64 = i64) -> Result<(), String>;
            fn log_drawer_open(authorised_by: i64 = i64, user_id: i64 = i64, session_id: Option<i64> = Option<i64>) -> Result<(), StorageError>;
            fn session_ids(user_id: i64 = i64) -> Result<Vec<i64>, StorageError>;
            fn open_session_for(user_id: i64 = i64, float_cents: Option<i64> = Option<i64>, by: i64 = i64) -> Result<bool, StorageError>;
            fn session_is_open(session_id: i64 = i64) -> Result<Option<bool>, StorageError>;
            fn open_shifts() -> Result<Vec<(i64, String, i64, i64)>, StorageError>;
        }
    }
}

impl ConfigStore for Remote {}
