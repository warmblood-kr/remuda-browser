use crate::PairingCredentials;
use security_framework::{
    access_control::{ProtectionMode, SecAccessControl},
    passwords::{
        delete_generic_password, generic_password, set_generic_password_options, PasswordOptions,
    },
};
use std::io;
use zeroize::Zeroizing;

const SERVICE: &str = "dev.remuda.browser.client-key";
const ITEM_NOT_FOUND: i32 = -25300;

pub(crate) struct Keychain;

impl PairingCredentials for Keychain {
    fn read(&self, account: &str) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        match generic_password(PasswordOptions::new_generic_password(SERVICE, account)) {
            Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    fn write(&self, account: &str, data: &[u8]) -> io::Result<()> {
        let mut entry = PasswordOptions::new_generic_password(SERVICE, account);
        let protection = SecAccessControl::create_with_protection(
            Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
            0,
        )
        .map_err(io::Error::other)?;
        entry.set_access_control(protection);
        set_generic_password_options(data, entry).map_err(io::Error::other)
    }

    fn remove(&self, account: &str) -> io::Result<()> {
        match delete_generic_password(SERVICE, account) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}
