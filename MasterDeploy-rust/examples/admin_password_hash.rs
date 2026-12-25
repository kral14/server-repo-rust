use masterdeploy_rust::auth::{hash_password_sync, verify_password_sync};
use std::io::{self, Read};
fn main() {
    let mut password = String::new();
    io::stdin().read_to_string(&mut password).unwrap();
    assert!(password.chars().count() >= 8 && password.len() <= 256);
    let hash = hash_password_sync(password.as_str().into()).unwrap();
    assert!(verify_password_sync(&password, &hash));
    print!("{}", hash);
}

