//! Setup > Users (manager): the account list and the Add / Edit User dialog. The rules (names in
//! upper case, a blank password keeps the old one, the last active manager is protected, you can't
//! delete yourself) are in `pos_core::user_admin`; this file connects them to the page.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use pos_core::{
    cannot_delete_message, delete_question, filter_users, is_only_active_manager, new_password_hash, Role, User, UserAdminRepository, UserEdit, UserForm,
    ONLY_MANAGER_CANNOT_DELETE, StockRepository,
};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::{groups::ConfirmSlot, supervisor::Ctx, SupervisorWindow, UserRowData, UsersState};

const ROLES: [Role; 3] = [Role::Cashier, Role::Supervisor, Role::Manager];

struct State {
    /// Everyone (the list is short, so it is filtered here rather than in the database).
    all: Vec<User>,
    /// The ids shown, in the order shown (what a clicked row means).
    shown: Vec<i64>,
    editing: Option<i64>,
}

#[derive(Clone)]
struct Env {
    weak: Weak<SupervisorWindow>,
    ctx: Arc<Ctx>,
    slot: ConfirmSlot,
    me: i64,
    st: Rc<RefCell<State>>,
}

#[derive(Clone)]
pub struct Users(Env);

impl Users {
    /// Opening the page (or coming back to it) reloads the accounts, since another manager may have
    /// changed them, and keeps the search and role filter that were typed.
    pub fn load(&self, win: &SupervisorWindow) {
        self.0.reload(win);
    }
}

fn role_index_of(role: Role) -> i32 {
    ROLES.iter().position(|r| *r == role).unwrap_or(0) as i32
}

impl Env {
    fn reload(&self, win: &SupervisorWindow) {
        match self.ctx.users.list_users() {
            Ok(all) => {
                self.st.borrow_mut().all = all;
                self.filter(win);
            }
            Err(e) => win.global::<UsersState>().set_empty(format!("Could not read the users: {e}").into()),
        }
    }

    fn filter(&self, win: &SupervisorWindow) {
        let s = win.global::<UsersState>();
        let role = usize::try_from(s.get_role_index() - 1).ok().and_then(|i| ROLES.get(i)).copied();
        let search = s.get_search().to_string();
        let (rows, ids): (Vec<UserRowData>, Vec<i64>) = {
            let st = self.st.borrow();
            filter_users(&st.all, &search, role)
                .into_iter()
                .map(|u| {
                    (
                        UserRowData {
                            id: u.id as i32,
                            name: u.full_name.as_str().into(),
                            username: u.username.as_str().into(),
                            role: capitalize(u.role.as_str()).into(),
                            role_code: role_index_of(u.role),
                            active: u.is_active,
                        },
                        u.id,
                    )
                })
                .unzip()
        };
        s.set_empty(if self.st.borrow().all.is_empty() { "No users yet. Click “+ Add User”." } else { "No users match." }.into());
        self.st.borrow_mut().shown = ids;
        s.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn open_add(&self, win: &SupervisorWindow) {
        self.st.borrow_mut().editing = None;
        let s = win.global::<UsersState>();
        s.set_dialog_title("Add User".into());
        s.set_d_name("".into());
        s.set_d_username("".into());
        s.set_d_password("".into());
        s.set_d_password_placeholder("Password".into());
        s.set_d_role_index(0);
        s.set_d_active(true);
        s.set_d_can_delete(false);
        s.set_d_error("".into());
        s.set_dialog_open(true);
    }

    fn open_edit(&self, win: &SupervisorWindow, row: usize) {
        let Some(id) = self.st.borrow().shown.get(row).copied() else { return };
        let Some(u) = self.st.borrow().all.iter().find(|u| u.id == id).cloned() else { return };
        self.st.borrow_mut().editing = Some(id);
        let s = win.global::<UsersState>();
        s.set_dialog_title(format!("Edit: {}", u.full_name).into());
        s.set_d_name(u.full_name.as_str().into());
        s.set_d_username(u.username.as_str().into());
        s.set_d_password("".into());
        s.set_d_password_placeholder("Password (leave blank to keep)".into());
        s.set_d_role_index(role_index_of(u.role));
        s.set_d_active(u.is_active);
        s.set_d_can_delete(u.id != self.me); // you can't delete the account you are logged in as
        s.set_d_error("".into());
        s.set_dialog_open(true);
    }

    fn form(&self, win: &SupervisorWindow) -> UserForm {
        let s = win.global::<UsersState>();
        UserForm {
            full_name: s.get_d_name().to_string(),
            username: s.get_d_username().to_string(),
            password: s.get_d_password().to_string(),
            role: ROLES.get(s.get_d_role_index().max(0) as usize).copied().unwrap_or(Role::Cashier),
            active: s.get_d_active(),
        }
    }

    fn fail(&self, win: &SupervisorWindow, msg: impl Into<String>) {
        win.global::<UsersState>().set_d_error(msg.into().into());
    }

    fn save(&self, win: &SupervisorWindow) {
        let form = self.form(win);
        let editing = self.st.borrow().editing;
        let only_manager = match editing.map(|id| self.ctx.users.get_user(id)) {
            Some(Ok(Some(u))) => is_only_active_manager(&*self.ctx.users, &u).unwrap_or(false),
            _ => false,
        };
        if let Err(msg) = form.check(editing.is_some(), only_manager) {
            return self.fail(win, msg);
        }
        // a blank (or all-spaces) password on an edit keeps the old one
        let hash = if form.password.trim().is_empty() {
            None
        } else {
            match new_password_hash(&form.password) {
                Ok(h) => Some(h),
                Err(e) => return self.fail(win, e.to_string()),
            }
        };
        let result = match editing {
            None => self
                .ctx
                .users
                .add_user(&form.full_name_stored(), &form.username_stored(), hash.as_deref().unwrap_or_default(), form.role, form.active)
                .map(|_| ()),
            Some(id) => self
                .ctx
                .users
                .update_user(
                    id,
                    &UserEdit { full_name: form.full_name_stored(), username: form.username_stored(), password_hash: hash, role: form.role, is_active: form.active },
                )
                .map(|_| ()),
        };
        match result {
            Ok(()) => {
                win.global::<UsersState>().set_dialog_open(false);
                self.reload(win);
            }
            Err(e) => self.fail(win, e.to_string()),
        }
    }

    fn delete(&self, win: &SupervisorWindow) {
        let Some(id) = self.st.borrow().editing else { return };
        if id == self.me {
            return;
        }
        let Some(u) = self.st.borrow().all.iter().find(|u| u.id == id).cloned() else { return };
        if is_only_active_manager(&*self.ctx.users, &u).unwrap_or(false) {
            return self.fail(win, ONLY_MANAGER_CANNOT_DELETE);
        }
        // an account with history is deactivated, never deleted: deleting would erase who did what
        let mut history = self.ctx.users.history_of(id).unwrap_or_default();
        if self.ctx.products.stock_changes_by(id).unwrap_or(0) > 0 {
            history.push("stock changes".to_string());
        }
        if !history.is_empty() {
            return self.fail(win, cannot_delete_message(&u.full_name, &history));
        }
        let env = self.clone();
        let name = win.global::<UsersState>().get_d_name().to_string();
        crate::groups::ask(
            win,
            &self.slot,
            "Delete User",
            &delete_question(&name),
            "Delete",
            Box::new(move |win| match env.ctx.users.delete_user(id) {
                Ok(_) => {
                    win.global::<UsersState>().set_dialog_open(false);
                    env.reload(win);
                }
                Err(e) => env.fail(win, format!("Delete failed: {e}")),
            }),
        );
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Connects the Users page and its dialog to storage.
pub fn wire(win: &SupervisorWindow, ctx: Arc<Ctx>, slot: ConfirmSlot, me: i64) -> Users {
    let env = Env { weak: win.as_weak(), ctx, slot, me, st: Rc::new(RefCell::new(State { all: Vec::new(), shown: Vec::new(), editing: None })) };
    let s = win.global::<UsersState>();
    macro_rules! on {
        ($setter:ident, |$e:ident, $w:ident $(, $arg:ident)*| $body:expr) => {{
            let $e = env.clone();
            s.$setter(move |$($arg),*| {
                if let Some($w) = $e.weak.upgrade() {
                    $body
                }
            });
        }};
    }
    on!(on_filter_changed, |e, w| e.filter(&w));
    on!(on_add, |e, w| e.open_add(&w));
    on!(on_edit, |e, w, i| e.open_edit(&w, i.max(0) as usize));
    on!(on_save, |e, w| e.save(&w));
    on!(on_delete_user, |e, w| e.delete(&w));
    on!(on_cancel, |e, w| {
        let _ = e;
        w.global::<UsersState>().set_dialog_open(false);
    });
    Users(env)
}
