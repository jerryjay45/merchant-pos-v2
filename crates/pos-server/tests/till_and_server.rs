//! The same checks against the SQLite stores directly and through a server on this PC.

use std::{
    net::TcpListener,
    sync::Arc,
    thread,
};

use pos_core::{BusinessDetails, BusinessInfo, ConfigRepository, Role, UserEdit, QUICK_KEY_SLOTS};
use pos_db::{ConfigDb, ConfigStore, UsersDb, UsersStore};
use pos_server::{serve, Identity, Remote, Stores};

/// A server with empty databases, and its address and code.
fn server() -> (String, String) {
    let identity = Identity::new().unwrap();
    let code = identity.code();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let stores = Stores { users: Arc::new(UsersDb::open_in_memory().unwrap()), config: Arc::new(ConfigDb::open_in_memory().unwrap()) };
    thread::spawn(move || serve(listener, &identity, stores).unwrap());
    (address, code)
}

fn settings(c: &dyn ConfigStore) {
    assert_eq!(c.get("missing").unwrap(), None);
    c.set("a", "2").unwrap();
    c.set_many(&[("b".into(), "yes".into())]).unwrap();
    assert_eq!((c.get("a").unwrap().unwrap(), c.get_bool("b", false).unwrap()), ("2".into(), true));
    let info = BusinessInfo { name: "SHOP".into(), ..Default::default() };
    c.apply_setup(&info, &[]).unwrap();
    assert_eq!(c.business().unwrap().name, "SHOP");
    let details = BusinessDetails { name: "SHOP 2".into(), subtitle: "Ünïcode ✓".into(), ..Default::default() };
    c.save_business_details(&details).unwrap();
    assert_eq!(c.business_details().unwrap(), details);
    let mut keys = vec![None; QUICK_KEY_SLOTS];
    keys[1] = Some(9);
    c.save_quick_key_ids(&keys).unwrap();
    assert_eq!(c.quick_key_ids().unwrap(), keys);
    assert!(c.save_quick_key_ids(&[None]).is_err(), "a refusal comes back as an error");
}

fn people_and_drawers(u: &dyn UsersStore) {
    let boss = u.add_user("Big Boss", "boss", "h1", Role::Manager, true).unwrap();
    let sam = u.insert_user("Sam", "sam", "h2", Role::Cashier).unwrap();
    assert_eq!(u.add_user("Other", "SAM", "h", Role::Cashier, true).unwrap_err().0, "That username is already taken.");
    let found = u.find_by_username("boss").unwrap().unwrap();
    assert_eq!((found.user.id, found.password_hash.as_str()), (boss, "h1"));
    assert_eq!((u.user_count().unwrap(), u.manager_count().unwrap(), u.count_active_managers(Some(boss)).unwrap()), (2, 1, 0));
    assert_eq!(u.list_users().unwrap().len(), 2);
    assert_eq!(u.get_user(sam).unwrap().unwrap().username, "SAM");
    let edit = UserEdit { full_name: "Samuel".into(), username: "sam".into(), password_hash: None, role: Role::Cashier, is_active: true };
    assert!(u.update_user(sam, &edit).unwrap());
    assert_eq!(u.full_names(&[sam]).unwrap(), [(sam, "SAMUEL".to_string())]);
    assert_eq!((u.full_name(Some(boss)), u.full_name(None)), ("BIG BOSS".to_string(), String::new()));
    assert!(u.history_of(sam).unwrap().is_empty());

    let shift = u.start_shift(sam, 50_000).unwrap();
    assert!(u.has_open_session(sam).unwrap() && u.open_shift(sam).unwrap() == Some(shift));
    assert!(!u.open_session_for(sam, Some(1), boss).unwrap());
    u.confirm_float(shift).unwrap();
    u.set_float(shift, 45_000, boss).unwrap();
    assert_eq!(u.shift_state(shift).unwrap().float, Some(45_000));
    u.add_shift_sales(shift, 100).unwrap();
    assert_eq!(u.add_paid_out(shift, 0, "x", false, boss).unwrap_err(), "Enter an amount greater than 0.");
    u.add_paid_out(shift, 2_000, "ICE", false, boss).unwrap();
    assert_eq!(u.cash_removed(shift).unwrap(), (2_000, 0));
    u.log_drawer_open(boss, sam, Some(shift)).unwrap();
    assert_eq!(u.open_shifts().unwrap().len(), 1);
    assert!(u.close_shift(shift, 100, boss).unwrap());
    assert_eq!(u.session_is_open(shift).unwrap(), Some(false));
    u.set_cashier_count(shift, 43_000, sam).unwrap();
    u.set_count(shift, 42_950, boss).unwrap();
    let r = u.session_record(shift).unwrap();
    assert_eq!((r.counted, r.cashier_count, r.drawer_opens, r.removed.len()), (Some(429.5), Some(430.0), 1, 1));
    assert!(u.session_record(999_999).is_err());
    u.open_session(sam).unwrap();
    assert_eq!(u.session_ids(sam).unwrap().len(), 2);
    assert!(u.delete_user(sam).unwrap());
}

#[test]
fn directly() {
    settings(&ConfigDb::open_in_memory().unwrap());
    people_and_drawers(&UsersDb::open_in_memory().unwrap());
}

#[test]
fn through_the_server() {
    let (address, code) = server();
    let remote = Remote::connect(&address, &code).unwrap();
    settings(&remote);
    people_and_drawers(&remote);
    // a second till sees the first one's work
    assert_eq!(Remote::connect(&address, &code).unwrap().get("a").unwrap().as_deref(), Some("2"));
}

#[test]
fn the_wrong_code_or_server_is_turned_away() {
    let (address, code) = server();
    let (secret, print) = code.split_once('-').unwrap();
    let wrong_secret = format!("{}-{print}", "0".repeat(secret.len()));
    assert_eq!(Remote::connect(&address, &wrong_secret).err().unwrap(), "The server refused the connection code.");
    // another server's certificate: nothing is said to it, not even the secret
    let (other, _) = server();
    assert!(Remote::connect(&other, &code).err().unwrap().contains("can't be reached"));
    assert!(Remote::connect(&address, "abc").is_err());
    assert!(Remote::connect("127.0.0.1:1", &code).err().unwrap().contains("can't be reached"));
}

#[test]
fn a_server_keeps_its_code_across_restarts() {
    let dir = std::env::temp_dir().join(format!("pos-identity-{}", std::process::id()));
    let first = Identity::load_or_create(&dir).unwrap().code();
    assert_eq!(Identity::load_or_create(&dir).unwrap().code(), first);
    std::fs::remove_dir_all(dir).ok();
}
