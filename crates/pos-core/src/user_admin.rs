//! Setup > Users: adding, editing and deleting accounts. The rules are the Python
//! `ui/manager/user_dialog.py` and `core/db_users.py` ones: names and usernames are stored upper
//! case; a blank password on an edit keeps the old one; the last active manager can't be demoted,
//! deactivated or deleted; you can't delete the account you are logged in as.

use std::sync::Arc;

use crate::{
    repo::StorageError,
    user::{Role, User},
};

/// What the Add / Edit User dialog holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserForm {
    pub full_name: String,
    pub username: String,
    /// Typed password; blank on an edit means "keep the old one".
    pub password: String,
    pub role: Role,
    pub active: bool,
}

impl UserForm {
    /// `editing`: an existing account is being changed. `only_active_manager`: that account is the
    /// only active manager there is.
    pub fn check(&self, editing: bool, only_active_manager: bool) -> Result<(), String> {
        if self.full_name.trim().is_empty() || self.username.trim().is_empty() {
            return Err("Full name and username are required.".to_string());
        }
        if !editing && self.password.trim().is_empty() {
            return Err("Password required for new user.".to_string());
        }
        if editing && only_active_manager && (self.role != Role::Manager || !self.active) {
            return Err("This is the only active manager. Create or keep another active manager before demoting or deactivating it.".to_string());
        }
        Ok(())
    }

    pub fn full_name_stored(&self) -> String {
        self.full_name.trim().to_uppercase()
    }

    pub fn username_stored(&self) -> String {
        self.username.trim().to_uppercase()
    }
}

/// The changes an edit writes. A `None` password hash leaves the password alone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UserEdit {
    pub full_name: String,
    pub username: String,
    pub password_hash: Option<String>,
    pub role: Role,
    pub is_active: bool,
}

pub trait UserAdminRepository: Send + Sync {
    /// Everyone, ordered by role and then name (the order the list shows).
    fn list_users(&self) -> Result<Vec<User>, StorageError>;
    fn get_user(&self, id: i64) -> Result<Option<User>, StorageError>;
    /// Fails with "That username is already taken." when another account has it (any letter case).
    fn add_user(&self, full_name: &str, username: &str, password_hash: &str, role: Role, active: bool) -> Result<i64, StorageError>;
    fn update_user(&self, id: i64, edit: &UserEdit) -> Result<bool, StorageError>;
    /// Active manager accounts, optionally leaving one out.
    fn count_active_managers(&self, exclude_id: Option<i64>) -> Result<u64, StorageError>;
    /// What this account has on record in the users database, in words ("cashier sessions", ...):
    /// everything that points at it. Empty for an account nobody ever did anything with.
    fn history_of(&self, id: i64) -> Result<Vec<String>, StorageError>;
    /// "Deletes" the account: it is archived, never removed. The row stays (so its sessions, cash
    /// logs and the names in every history keep working, and the archive tool can still read it),
    /// but it leaves the list, can never log in again, and its username is released for reuse.
    fn delete_user(&self, id: i64) -> Result<bool, StorageError>;
}

impl<T: UserAdminRepository + ?Sized> UserAdminRepository for Arc<T> {
    fn list_users(&self) -> Result<Vec<User>, StorageError> {
        (**self).list_users()
    }
    fn get_user(&self, id: i64) -> Result<Option<User>, StorageError> {
        (**self).get_user(id)
    }
    fn add_user(&self, full_name: &str, username: &str, password_hash: &str, role: Role, active: bool) -> Result<i64, StorageError> {
        (**self).add_user(full_name, username, password_hash, role, active)
    }
    fn update_user(&self, id: i64, edit: &UserEdit) -> Result<bool, StorageError> {
        (**self).update_user(id, edit)
    }
    fn count_active_managers(&self, exclude_id: Option<i64>) -> Result<u64, StorageError> {
        (**self).count_active_managers(exclude_id)
    }
    fn history_of(&self, id: i64) -> Result<Vec<String>, StorageError> {
        (**self).history_of(id)
    }
    fn delete_user(&self, id: i64) -> Result<bool, StorageError> {
        (**self).delete_user(id)
    }
}

/// Is this account an active manager and the only one?
pub fn is_only_active_manager(repo: &(impl UserAdminRepository + ?Sized), user: &User) -> Result<bool, StorageError> {
    Ok(user.role == Role::Manager && user.is_active && repo.count_active_managers(Some(user.id))? == 0)
}

/// The list as the page shows it: `search` matches the name or the username (any letter case), and
/// `role` limits it to one role.
pub fn filter_users<'a>(users: &'a [User], search: &str, role: Option<Role>) -> Vec<&'a User> {
    let q = search.trim().to_lowercase();
    users
        .iter()
        .filter(|u| (q.is_empty() || u.full_name.to_lowercase().contains(&q) || u.username.to_lowercase().contains(&q)) && role.is_none_or(|r| u.role == r))
        .collect()
}

/// What Delete does, said before it does it. `kept` is what the account has on record.
pub fn delete_question(full_name: &str, kept: &[String]) -> String {
    let mut s = format!(
        "Delete '{}'?\n\nThe account leaves the list and can no longer log in. Its username can be used again.",
        full_name.trim()
    );
    if kept.is_empty() {
        s.push_str("\n\nTransaction history will not be affected.");
    } else {
        s.push_str(&format!("\n\nIts history stays on record and can still be read: {}.", kept.join(", ")));
    }
    s
}

pub const ONLY_MANAGER_CANNOT_DELETE: &str = "This is the only active manager account.";

#[cfg(test)]
mod tests {
    use super::*;

    fn form(name: &str, user: &str, pw: &str, role: Role, active: bool) -> UserForm {
        UserForm { full_name: name.into(), username: user.into(), password: pw.into(), role, active }
    }

    #[test]
    fn the_dialog_checks_in_the_python_order_with_the_python_words() {
        assert_eq!(form("", "A", "x", Role::Cashier, true).check(false, false).unwrap_err(), "Full name and username are required.");
        assert_eq!(form("Jo", "  ", "x", Role::Cashier, true).check(true, false).unwrap_err(), "Full name and username are required.");
        assert_eq!(form("Jo", "JO", "", Role::Cashier, true).check(false, false).unwrap_err(), "Password required for new user.");
        assert_eq!(form("Jo", "JO", "   ", Role::Cashier, true).check(false, false).unwrap_err(), "Password required for new user.");
        // an edit may leave the password blank
        assert!(form("Jo", "JO", "", Role::Cashier, true).check(true, false).is_ok());
        // the only active manager can't be demoted or deactivated, but can be edited otherwise
        let msg = "This is the only active manager. Create or keep another active manager before demoting or deactivating it.";
        assert_eq!(form("Jo", "JO", "", Role::Supervisor, true).check(true, true).unwrap_err(), msg);
        assert_eq!(form("Jo", "JO", "", Role::Manager, false).check(true, true).unwrap_err(), msg);
        assert!(form("Jo", "JO", "new", Role::Manager, true).check(true, true).is_ok());
        // names are stored upper case and trimmed
        let f = form("  jane smith ", " jane ", "", Role::Cashier, true);
        assert_eq!((f.full_name_stored().as_str(), f.username_stored().as_str()), ("JANE SMITH", "JANE"));
    }

    #[test]
    fn the_list_filters_by_name_or_username_and_role() {
        let u = |id, name: &str, user: &str, role| User { id, full_name: name.into(), username: user.into(), role, is_active: true };
        let users = vec![u(1, "JANE SMITH", "JSMITH", Role::Cashier), u(2, "OMAR BROWN", "OBROWN", Role::Manager), u(3, "ANA SMITH", "ANA", Role::Supervisor)];
        assert_eq!(filter_users(&users, "", None).len(), 3);
        assert_eq!(filter_users(&users, "smith", None).iter().map(|u| u.id).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(filter_users(&users, " OBR ", None).iter().map(|u| u.id).collect::<Vec<_>>(), [2]);
        assert_eq!(filter_users(&users, "smith", Some(Role::Supervisor)).iter().map(|u| u.id).collect::<Vec<_>>(), [3]);
        assert!(filter_users(&users, "nobody", None).is_empty());
        assert_eq!(
            delete_question(" JANE ", &[]),
            "Delete 'JANE'?\n\nThe account leaves the list and can no longer log in. Its username can be used again.\n\nTransaction history will not be affected."
        );
        assert_eq!(
            delete_question("JANE", &["cashier sessions".to_string(), "stock changes".to_string()]),
            "Delete 'JANE'?\n\nThe account leaves the list and can no longer log in. Its username can be used again.\n\nIts history stays on record and can still be read: cashier sessions, stock changes."
        );
    }
}
