//! Each cashier's own till settings, under the same config keys as the Python app
//! (`core/cashier_prefs.py`), so they carry across both.
use crate::{repo::ConfigRepository, user::Role, SearchMode, StorageError};

const MODES: [(&str, SearchMode); 3] = [("hybrid", SearchMode::Hybrid), ("code", SearchMode::Code), ("name", SearchMode::Name)];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CashierPrefs {
    /// The type last picked with the mode button.
    pub search_mode: SearchMode,
    /// After a searched item is added, go back to `return_mode`.
    pub switch_back: bool,
    pub return_mode: SearchMode,
    /// The Print receipt box starts as this; `None` follows the shop.
    pub print_receipt: Option<bool>,
}

fn key(user: i64, name: &str) -> String {
    format!("cashier.{user}.{name}")
}

fn mode_word(mode: SearchMode) -> String {
    MODES.iter().find(|m| m.1 == mode).map(|m| m.0).unwrap_or("hybrid").into()
}

impl CashierPrefs {
    pub fn load(config: &dyn ConfigRepository, user: i64) -> Result<Self, StorageError> {
        let get = |name: &str| Ok::<_, StorageError>(config.get(&key(user, name))?.unwrap_or_default());
        let mode = |word: String| MODES.iter().find(|m| m.0 == word).map(|m| m.1).unwrap_or_default();
        Ok(Self {
            search_mode: mode(get("search_mode")?),
            switch_back: get("after_add")? == "return",
            return_mode: mode(get("return_mode")?),
            print_receipt: match get("print_receipt")?.as_str() {
                "on" => Some(true),
                "off" => Some(false),
                _ => None,
            },
        })
    }

    pub fn save(&self, config: &dyn ConfigRepository, user: i64) -> Result<(), StorageError> {
        let receipt = match self.print_receipt {
            Some(true) => "on",
            Some(false) => "off",
            None => "default",
        };
        config.set_many(&[
            (key(user, "search_mode"), mode_word(self.search_mode)),
            (key(user, "after_add"), if self.switch_back { "return" } else { "keep" }.into()),
            (key(user, "return_mode"), mode_word(self.return_mode)),
            (key(user, "print_receipt"), receipt.into()),
        ])
    }

    /// The search type shown at sign-in.
    pub fn starting_mode(&self) -> SearchMode {
        if self.switch_back { self.return_mode } else { self.search_mode }
    }
}

/// Only a cashier is held to the shop's choice; supervisors and managers can always change the box.
pub fn receipt_locked(config: &dyn ConfigRepository, role: Role) -> Result<bool, StorageError> {
    let may_skip = config.get("cashier_can_skip_receipt")?.map_or(true, |v| v.trim() == "1");
    Ok(role == Role::Cashier && !may_skip)
}
