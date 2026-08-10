//! A round trip through the OS credential store. It writes a throwaway
//! entry and removes it again, so it runs only when asked:
//! `cargo test -p viso-secure-storage -- --ignored`.

use std::time::{Duration, Instant};

use viso_secure_storage::{Reply, SecureStorage, ServiceResult};

/// The answer, waited for (the Secret Service and Android answer from a
/// worker thread).
fn wait<T>(mut reply: Reply<T>) -> ServiceResult<T> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(result) = reply.try_take() {
            return result;
        }
        assert!(Instant::now() < deadline, "the store did not answer");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Removes the entry however the test ends.
struct Cleanup<'a>(&'a SecureStorage, &'a str);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let _ = wait(self.0.remove(self.1));
    }
}

#[test]
#[ignore = "writes to the OS credential store"]
fn a_secret_round_trips_through_the_os_store() {
    let storage = SecureStorage::new("dev.viso.secure-storage-test");
    let key = format!("round-trip-{}", std::process::id());
    let _cleanup = Cleanup(&storage, &key);
    assert_eq!(wait(storage.get(&key)), Ok(None));
    assert_eq!(wait(storage.set(&key, b"first")), Ok(()));
    assert_eq!(wait(storage.set(&key, b"second \x00\xff")), Ok(()));
    assert_eq!(
        wait(storage.get(&key)),
        Ok(Some(b"second \x00\xff".to_vec()))
    );
    // Another app id does not see the entry.
    let other = SecureStorage::new("dev.viso.secure-storage-test.other");
    assert_eq!(wait(other.get(&key)), Ok(None));
    assert_eq!(wait(storage.remove(&key)), Ok(()));
    assert_eq!(wait(storage.remove(&key)), Ok(()));
    assert_eq!(wait(storage.get(&key)), Ok(None));
}
