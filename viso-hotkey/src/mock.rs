//! Hotkeys without a system: a test registers them, takes some as another
//! program would, and presses them.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::feed::Feed;
use crate::{Hotkey, HotkeyError, HotkeyId};

/// A stand-in for the system's hotkeys, for tests: [`Hotkeys::mock`] makes
/// the service that registers with it.
///
/// ```
/// use viso_hotkey::{Hotkey, Hotkeys, Key, Mock};
///
/// let mock = Mock::new();
/// let hotkeys = Hotkeys::mock(&mock);
/// let mut presses = hotkeys.presses();
/// let mut registering = hotkeys.register(Hotkey::primary(Key::Char('k')), "Search");
/// let id = registering.try_take().unwrap().unwrap();
/// assert!(mock.press(Hotkey::primary(Key::Char('k'))));
/// assert_eq!(presses.try_next(), Some(id));
/// ```
///
/// [`Hotkeys::mock`]: crate::Hotkeys::mock
#[derive(Clone, Default)]
pub struct Mock(pub(crate) Arc<MockState>);

#[derive(Default)]
pub(crate) struct MockState {
    pub(crate) feed: Feed,
    held: Mutex<Vec<(HotkeyId, Hotkey, String)>>,
    taken: Mutex<Vec<Hotkey>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Mock {
    pub fn new() -> Mock {
        Mock::default()
    }

    /// Have another program hold `hotkey`: registering it fails with
    /// [`HotkeyError::Taken`].
    pub fn take(&self, hotkey: Hotkey) {
        lock(&self.0.taken).push(hotkey);
    }

    /// Press `hotkey`: its press reaches the streams if the app registered
    /// it, which this answers.
    pub fn press(&self, hotkey: Hotkey) -> bool {
        let id = lock(&self.0.held)
            .iter()
            .find(|held| held.1 == hotkey)
            .map(|held| held.0);
        if let Some(id) = id {
            self.0.feed.deliver(id);
        }
        id.is_some()
    }

    /// The hotkeys registered, with their descriptions, oldest first.
    pub fn registered(&self) -> Vec<(Hotkey, String)> {
        lock(&self.0.held)
            .iter()
            .map(|(_, hotkey, description)| (*hotkey, description.clone()))
            .collect()
    }
}

impl MockState {
    pub(crate) fn register(
        &self,
        id: HotkeyId,
        hotkey: Hotkey,
        description: &str,
    ) -> Result<(), HotkeyError> {
        let mut held = lock(&self.held);
        if lock(&self.taken).contains(&hotkey) || held.iter().any(|h| h.1 == hotkey) {
            return Err(HotkeyError::Taken);
        }
        held.push((id, hotkey, description.to_owned()));
        Ok(())
    }

    pub(crate) fn unregister(&self, id: HotkeyId) {
        lock(&self.held).retain(|held| held.0 != id);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Hotkey, HotkeyError, Hotkeys, Key, Mock};

    #[test]
    fn a_held_hotkey_is_taken_and_a_let_go_one_is_silent() {
        let mock = Mock::new();
        let hotkeys = Hotkeys::mock(&mock);
        let mut presses = hotkeys.presses();
        let search = Hotkey::primary(Key::Char('k'));
        let palette = Hotkey::new(Key::F(9));
        mock.take(Hotkey::primary(Key::Space));
        let taken = hotkeys
            .register(Hotkey::primary(Key::Space), "Taken")
            .try_take();
        assert_eq!(taken, Some(Err(HotkeyError::Taken)));
        let invalid = hotkeys
            .register(Hotkey::new(Key::Char('k')), "Bare")
            .try_take();
        assert_eq!(invalid, Some(Err(HotkeyError::Invalid)));
        let a = hotkeys
            .register(search, "Search")
            .try_take()
            .unwrap()
            .unwrap();
        let b = hotkeys
            .register(palette, "Palette")
            .try_take()
            .unwrap()
            .unwrap();
        assert_ne!(a, b);
        // The app's own hotkey, twice, is taken too.
        assert_eq!(
            hotkeys.register(search, "Again").try_take(),
            Some(Err(HotkeyError::Taken))
        );
        assert!(mock.press(palette) && mock.press(search));
        assert_eq!((presses.try_next(), presses.try_next()), (Some(b), Some(a)));
        hotkeys.unregister(a);
        assert!(!mock.press(search));
        assert_eq!(presses.try_next(), None);
        assert_eq!(mock.registered(), [(palette, "Palette".to_owned())]);
    }
}
