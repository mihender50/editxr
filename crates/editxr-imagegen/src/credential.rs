//! Credential helper (ADR-039): OS keychain first, then the environment.
//! Missing/blank entries and unavailable stores permit fallback; denial or
//! corrupt data fails closed. Lookup returns non-secret source information.
//!
//! * The key is never accepted on argv; [`read_key_interactive`] uses
//!   `rpassword` (no echo) and [`read_key_from_reader`] backs tests and pipes.
//! * An unavailable-store fallback carries a warning in [`KeySource`].
//!   The caller must disclose it before dispatch; lookup itself sends nothing.
//! * Error text is built from fixed strings. Platform error text is not
//!   forwarded, so nothing the OS says can carry key material into a message.

use crate::secret::{is_forbidden_display_char, ApiKey};
use std::fmt;
use std::io::Read;

/// Environment fallback consulted after an absent or unavailable keychain.
pub const ENV_VAR: &str = "EDITXR_IMAGE_API_KEY";
/// Keychain item service name (macOS Keychain, Credential Manager, keyutils).
pub const KEYRING_SERVICE: &str = "editxr-image-key";
const KEYRING_ACCOUNT: &str = "default";
/// Longest key accepted on entry. Real provider keys are about 40 characters.
const MAX_KEY_CHARS: usize = 512;
/// Most bytes read from piped stdin while looking for a key.
const READ_LIMIT_BYTES: u64 = 4096;

/// Why the keychain could not answer. Fixed text only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// The keychain is locked or access was denied.
    Locked,
    /// The platform store is unavailable (service missing, IO error, ...).
    Platform,
    /// A stored value was not valid text, or was rejected as invalid.
    BadData,
    /// The compiled keyring backend does not persist (for example the
    /// in-memory mock, which is what `keyring` falls back to when no platform
    /// feature is enabled). Storing would silently lose the key.
    NotPersistent,
}

impl StoreError {
    /// Explains the permitted environment fallback policy alongside store repair or unlock.
    const fn fallback_policy_guidance(self) -> &'static str {
        match self {
            Self::Platform | Self::NotPersistent => {
                "repair or unlock the credential store, or set EDITXR_IMAGE_API_KEY to use the permitted environment fallback"
            }
            Self::Locked | Self::BadData => {
                "repair or unlock the credential store (EDITXR_IMAGE_API_KEY environment fallback is not permitted when the store is locked or corrupt)"
            }
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Locked => "the keychain is locked or access was denied",
            Self::Platform => "the keychain service failed or is not available on this system",
            Self::BadData => "the keychain holds an unusable value for the image key",
            Self::NotPersistent => {
                "this build's keychain backend does not persist keys, so nothing was stored"
            }
        })
    }
}

impl std::error::Error for StoreError {}

/// Storage seam for the key: the OS keychain in production, in-memory in tests.
pub trait KeyStore: Send + Sync {
    /// `Ok(None)` means "no item"; any failure to ask is an `Err`.
    ///
    /// # Errors
    ///
    /// Returns a [`StoreError`] when the store could not answer.
    fn get(&self) -> Result<Option<ApiKey>, StoreError>;

    /// Stores (or replaces) the key.
    ///
    /// # Errors
    ///
    /// Returns a [`StoreError`] when the store refused or failed.
    fn set(&self, key: &ApiKey) -> Result<(), StoreError>;
}

/// [`KeyStore`] over the `keyring` crate, item service `editxr-image-key`.
///
/// `set` refuses (with [`StoreError::NotPersistent`]) when the backend does not
/// persist, so `image-key set` can never report success while storing nothing.
pub struct KeyringStore {
    entry: Result<keyring::Entry, StoreError>,
    persistent: bool,
}

/// True for backends that keep the secret beyond the process.
fn is_persistent(p: &keyring::credential::CredentialPersistence) -> bool {
    use keyring::credential::CredentialPersistence as P;
    matches!(p, P::UntilReboot | P::UntilDelete)
}

impl KeyringStore {
    /// The platform store (macOS Keychain, Windows Credential Manager, Linux
    /// keyutils), via the default builder of the compiled-in features.
    #[must_use]
    pub fn new() -> Self {
        Self::with_builder(&*keyring::default::default_credential_builder())
    }

    /// A store over an explicit builder. Access requires a persistent backend.
    #[must_use]
    pub fn with_builder(builder: &keyring::credential::CredentialBuilder) -> Self {
        let persistent = is_persistent(&builder.persistence());
        let entry = builder
            .build(None, KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map(keyring::Entry::new_with_credential)
            .map_err(|e| map_keyring(&e));
        Self { entry, persistent }
    }

    /// Test seam: like [`Self::with_builder`] but lets `set` run on a
    /// non-persistent backend (the keyring mock).
    #[cfg(test)]
    fn with_builder_allowing_ephemeral(builder: &keyring::credential::CredentialBuilder) -> Self {
        let mut store = Self::with_builder(builder);
        store.persistent = true;
        store
    }

    #[cfg(test)]
    fn entry(&self) -> &keyring::Entry {
        self.entry.as_ref().expect("entry")
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

fn map_keyring(err: &keyring::Error) -> StoreError {
    match err {
        keyring::Error::NoStorageAccess(_) => StoreError::Locked,
        keyring::Error::BadEncoding(_)
        | keyring::Error::Invalid(_, _)
        | keyring::Error::TooLong(_, _) => StoreError::BadData,
        _ => StoreError::Platform,
    }
}

impl KeyStore for KeyringStore {
    fn get(&self) -> Result<Option<ApiKey>, StoreError> {
        if !self.persistent {
            return Err(StoreError::NotPersistent);
        }
        let entry = self.entry.as_ref().map_err(|e| *e)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(ApiKey::new(secret))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring(&err)),
        }
    }

    fn set(&self, key: &ApiKey) -> Result<(), StoreError> {
        if !self.persistent {
            return Err(StoreError::NotPersistent);
        }
        let entry = self.entry.as_ref().map_err(|e| *e)?;
        entry
            .set_password(key.expose())
            .map_err(|e| map_keyring(&e))
    }
}

/// Where a resolved key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// `EDITXR_IMAGE_API_KEY`.
    Env,
    /// Env fallback after an unavailable store; disclose before network dispatch.
    EnvFallback(StoreError),
    /// The OS keychain item.
    Keychain,
}

/// Why no key could be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialError {
    /// No env var and no keychain item.
    Missing,
    /// The store failed and no allowed fallback produced a key.
    KeychainUnavailable(StoreError),
    /// Nonempty malformed or over-limit data. Contains only its source.
    InvalidValue(KeySource),
}

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(
                f,
                "no image API key is configured; run `editxr image-key set` or set {ENV_VAR}"
            ),
            Self::KeychainUnavailable(why) => write!(
                f,
                "cannot read the image API key from the OS keychain ({why}); {}",
                why.fallback_policy_guidance()
            ),
            Self::InvalidValue(_) => {
                f.write_str("the configured image API key is invalid; replace it at its source")
            }
        }
    }
}

impl std::error::Error for CredentialError {}

/// Presence report for `editxr image-key status`. Never carries the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    /// A key is available from this source.
    Configured(KeySource),
    /// No key anywhere.
    Missing,
    /// The keychain could not be asked and the env var is unset.
    KeychainUnavailable(StoreError),
    /// Invalid configured data, with no secret text.
    InvalidValue(KeySource),
}

impl fmt::Display for KeyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configured(KeySource::Env) => write!(f, "image key: set (from {ENV_VAR})"),
            Self::Configured(KeySource::EnvFallback(why)) => write!(f, "image key: set (from {ENV_VAR}; keychain unavailable: {why}; confirm fallback before generation)"),
            Self::InvalidValue(_) => f.write_str("image key: invalid configured value; replace it at its source"),
            Self::Configured(KeySource::Keychain) => {
                write!(f, "image key: set (OS keychain item {KEYRING_SERVICE})")
            }
            Self::Missing => write!(
                f,
                "image key: not set; run `editxr image-key set` or set {ENV_VAR}"
            ),
            Self::KeychainUnavailable(why) => {
                write!(
                    f,
                    "image key: keychain unavailable ({why}); {}",
                    why.fallback_policy_guidance()
                )
            }
        }
    }
}

type EnvReader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Resolves the keychain first, with explicit permitted fallback outcomes.
pub struct CredentialHelper<S: KeyStore> {
    store: S,
    env: EnvReader,
}

impl CredentialHelper<KeyringStore> {
    /// The production helper: process environment plus the OS keychain.
    #[must_use]
    pub fn system() -> Self {
        Self::with_parts(KeyringStore::new(), |name| std::env::var(name).ok())
    }
}

impl<S: KeyStore> CredentialHelper<S> {
    /// Builds a helper from a store and an environment reader (test seam).
    pub fn with_parts(
        store: S,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            env: Box::new(env),
        }
    }

    fn env_key(&self, source: KeySource) -> Result<Option<ApiKey>, CredentialError> {
        (self.env)(ENV_VAR)
            .map(ApiKey::new)
            .map(|key| normalize_key(key, source))
            .transpose()
            .map(Option::flatten)
    }

    /// Resolves a normalized keychain value before consulting the env fallback.
    /// Unavailable-store fallback is identified in the returned source, so the
    /// orchestrator can disclose it and obtain Proceed/Esc before dispatch.
    ///
    /// # Errors
    ///
    /// Missing, invalid data, and store errors are distinct fixed error classes.
    /// Locked or corrupt stores never fall back to the environment.
    pub fn lookup(&self) -> Result<(ApiKey, KeySource), CredentialError> {
        let unavailable = match self.store.get() {
            Ok(value) => {
                if let Some(key) = value
                    .map(|key| normalize_key(key, KeySource::Keychain))
                    .transpose()?
                    .flatten()
                {
                    return Ok((key, KeySource::Keychain));
                }
                None
            }
            Err(why @ (StoreError::Platform | StoreError::NotPersistent)) => Some(why),
            Err(why) => return Err(CredentialError::KeychainUnavailable(why)),
        };
        let source = unavailable.map_or(KeySource::Env, KeySource::EnvFallback);
        self.env_key(source)?
            .map(|key| (key, source))
            .ok_or_else(|| {
                unavailable.map_or(
                    CredentialError::Missing,
                    CredentialError::KeychainUnavailable,
                )
            })
    }

    /// Reports where a key is available from, without returning it.
    #[must_use]
    pub fn status(&self) -> KeyStatus {
        match self.lookup() {
            Ok((_, source)) => KeyStatus::Configured(source),
            Err(CredentialError::Missing) => KeyStatus::Missing,
            Err(CredentialError::KeychainUnavailable(why)) => KeyStatus::KeychainUnavailable(why),
            Err(CredentialError::InvalidValue(source)) => KeyStatus::InvalidValue(source),
        }
    }

    /// Stores `key` in the keychain.
    ///
    /// # Errors
    ///
    /// Returns the keychain failure; nothing falls back to a file.
    pub fn store(&self, key: &ApiKey) -> Result<(), StoreError> {
        self.store.set(key)
    }
}

/// True for characters rejected in an API key: Unicode whitespace plus
/// control (`Cc`), format (`Cf`, including bidi controls), and line/paragraph
/// separator characters covered by [`is_forbidden_display_char`].
fn is_rejected_key_char(c: char) -> bool {
    c.is_whitespace() || is_forbidden_display_char(c)
}

/// The owned input and normalized result both use zeroizing wrappers. Only
/// surrounding ASCII whitespace is ignored; nonempty malformed data is an error.
fn normalize_key(key: ApiKey, source: KeySource) -> Result<Option<ApiKey>, CredentialError> {
    let text = key.expose().trim_matches(|c: char| c.is_ascii_whitespace());
    if text.is_empty() {
        return Ok(None);
    }
    if text.chars().count() > MAX_KEY_CHARS || text.chars().any(is_rejected_key_char) {
        return Err(CredentialError::InvalidValue(source));
    }
    if text.len() == key.expose().len() {
        Ok(Some(key))
    } else {
        Ok(Some(ApiKey::new(text.to_owned())))
    }
}

/// Why a typed or piped key was rejected. Never includes the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryError {
    /// Nothing was entered.
    Empty,
    /// Longer than the accepted maximum.
    TooLong,
    /// Contains whitespace, control, or Unicode format/bidi-control characters.
    BadCharacters,
    /// Reading the input failed.
    Io,
}

impl fmt::Display for EntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the key was empty; nothing stored",
            Self::TooLong => "the key is longer than any real provider key; nothing stored",
            Self::BadCharacters => {
                "the key contains whitespace or control characters; nothing stored"
            }
            Self::Io => "could not read the key from the terminal",
        })
    }
}

impl std::error::Error for EntryError {}

fn validate_entry(raw: String) -> Result<ApiKey, EntryError> {
    let key = ApiKey::new(raw);
    let text = key.expose();
    if text.is_empty() {
        Err(EntryError::Empty)
    } else if text.chars().count() > MAX_KEY_CHARS {
        Err(EntryError::TooLong)
    } else if text.chars().any(is_rejected_key_char) {
        Err(EntryError::BadCharacters)
    } else {
        Ok(key)
    }
}

/// Reads a key from the terminal with echo disabled (`rpassword`). The prompt
/// goes to the terminal, not stdout.
///
/// # Errors
///
/// An [`EntryError`] for IO failure or an unusable key.
pub fn read_key_interactive(prompt: &str) -> Result<ApiKey, EntryError> {
    let raw = rpassword::prompt_password(prompt).map_err(|_| EntryError::Io)?;
    validate_entry(raw)
}

/// Reads one line from `reader` (piped stdin, tests) as a key.
///
/// # Errors
///
/// An [`EntryError`] for IO failure or an unusable key.
pub fn read_key_from_reader(reader: impl Read + 'static) -> Result<ApiKey, EntryError> {
    // Bound the read itself: `yes | editxr image-key set` must not grow memory.
    let bounded = reader.take(READ_LIMIT_BYTES);
    let config = rpassword::ConfigBuilder::new()
        .input_reader(bounded)
        .output_discard()
        .build();
    let raw = rpassword::read_password_with_config(config).map_err(|_| EntryError::Io)?;
    validate_entry(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    #[derive(Default)]
    struct FakeStore {
        item: Mutex<Option<String>>,
        fail: Mutex<Option<StoreError>>,
    }

    impl KeyStore for FakeStore {
        fn get(&self) -> Result<Option<ApiKey>, StoreError> {
            if let Some(e) = *self.fail.lock().unwrap() {
                return Err(e);
            }
            Ok(self.item.lock().unwrap().clone().map(ApiKey::new))
        }
        fn set(&self, key: &ApiKey) -> Result<(), StoreError> {
            if let Some(e) = *self.fail.lock().unwrap() {
                return Err(e);
            }
            *self.item.lock().unwrap() = Some(key.expose().to_owned());
            Ok(())
        }
    }

    fn helper(env: Option<&'static str>, store: FakeStore) -> CredentialHelper<FakeStore> {
        CredentialHelper::with_parts(store, move |name| {
            assert_eq!(name, ENV_VAR);
            env.map(str::to_owned)
        })
    }

    // traceability: F-059-UBI-05 - keychain wins without even reading the fallback
    #[test]
    fn keychain_wins_without_reading_the_env_fallback() {
        let store = FakeStore::default();
        *store.item.lock().unwrap() = Some("  from-keychain\n".into());
        let h = CredentialHelper::with_parts(store, |_| panic!("env must not be consulted"));
        let (key, source) = h.lookup().unwrap();
        assert_eq!(source, KeySource::Keychain);
        assert_eq!(key.expose(), "from-keychain");
    }

    // traceability: untraced - unset/blank env does not distinguish keychain-first order; the adjacent precedence test pins that clause
    #[test]
    fn keychain_is_used_when_env_is_unset_or_blank() {
        for env in [None, Some("   ")] {
            let store = FakeStore::default();
            *store.item.lock().unwrap() = Some(CANARY.into());
            let (key, source) = helper(env, store).lookup().unwrap();
            assert_eq!(source, KeySource::Keychain);
            assert_eq!(key.expose(), CANARY);
        }
    }

    // traceability: untraced - trims the environment value; the lookup requirement states order, distinct failure and argv rejection, not trimming
    #[test]
    fn env_value_is_trimmed() {
        let (key, _) = helper(Some("  abc123 \n"), FakeStore::default())
            .lookup()
            .unwrap();
        assert_eq!(key.expose(), "abc123");
    }

    // traceability: F-059-UBI-05 - denial and corrupt data never bypassed via env
    #[test]
    fn locked_or_corrupt_keychain_fails_closed_even_with_env() {
        for why in [StoreError::Locked, StoreError::BadData] {
            for env in [None, Some(CANARY)] {
                let store = FakeStore::default();
                *store.fail.lock().unwrap() = Some(why);
                let h = helper(env, store);
                assert_eq!(
                    h.lookup().unwrap_err(),
                    CredentialError::KeychainUnavailable(why)
                );
                let text = h.status().to_string();
                assert!(
                    !text.contains("instead"),
                    "must not suggest bypassing denial"
                );
                assert!(!text.contains(CANARY));
            }
        }
    }

    // traceability: F-059-UBI-05 - Platform and NotPersistent failures retain their identity with and without env fallback
    #[test]
    fn platform_store_failures_are_distinct_from_missing() {
        for why in [StoreError::Platform, StoreError::NotPersistent] {
            let store = FakeStore::default();
            *store.fail.lock().unwrap() = Some(why);
            let h = helper(None, store);
            assert_eq!(
                h.lookup().unwrap_err(),
                CredentialError::KeychainUnavailable(why)
            );
            assert_eq!(h.status(), KeyStatus::KeychainUnavailable(why));

            let store = FakeStore::default();
            *store.fail.lock().unwrap() = Some(why);
            let h = helper(Some(CANARY), store);
            let (key, source) = h.lookup().unwrap();
            assert_eq!(key.expose(), CANARY);
            assert_eq!(source, KeySource::EnvFallback(why));
            assert_eq!(
                h.status(),
                KeyStatus::Configured(KeySource::EnvFallback(why))
            );
        }
    }

    // traceability: F-059-UBI-05 - a missing or blank keychain item permits the env fallback
    #[test]
    fn missing_or_ascii_blank_keychain_uses_normalized_env() {
        for value in [None, Some(""), Some(" \t\r\n")] {
            let store = FakeStore::default();
            *store.item.lock().unwrap() = value.map(str::to_owned);
            let (key, source) = helper(Some(" \tgood-key\r\n"), store).lookup().unwrap();
            assert_eq!(source, KeySource::Env);
            assert_eq!(key.expose(), "good-key");
        }
    }

    // traceability: untraced - unavailable-store warning and fallback behavior are outside the lookup, distinct-failure, and argv clauses
    #[test]
    fn unavailable_keychain_fallback_has_a_non_secret_warning() {
        for why in [StoreError::Platform, StoreError::NotPersistent] {
            let store = FakeStore::default();
            *store.fail.lock().unwrap() = Some(why);
            assert_eq!(
                helper(None, store).lookup().unwrap_err(),
                CredentialError::KeychainUnavailable(why)
            );
            let store = FakeStore::default();
            *store.fail.lock().unwrap() = Some(why);
            let h = helper(Some(CANARY), store);
            assert_eq!(h.lookup().unwrap().0.expose(), CANARY);
            let text = h.status().to_string();
            assert!(
                text.contains("keychain unavailable"),
                "missing warning: {text}"
            );
            assert!(text.contains(ENV_VAR));
            assert!(!text.contains(CANARY));
        }
    }

    // traceability: F-059-UBI-05 - invalid keychain values fail closed without env fallback; key-length boundary at 511/512/513
    #[test]
    fn lookup_validates_both_sources_without_leaking_or_falling_back() {
        for from_store in [false, true] {
            for size in [MAX_KEY_CHARS - 1, MAX_KEY_CHARS, MAX_KEY_CHARS + 1] {
                let raw = "k".repeat(size);
                let store = FakeStore::default();
                *store.item.lock().unwrap() = from_store.then(|| raw.clone());
                let value = if from_store {
                    CANARY.to_owned()
                } else {
                    raw.clone()
                };
                let h = CredentialHelper::with_parts(store, move |_| Some(value.clone()));
                let result = h.lookup();
                if size <= MAX_KEY_CHARS {
                    let (key, source) = result.unwrap();
                    assert_eq!(key.expose().len(), size);
                    assert_eq!(
                        source,
                        if from_store {
                            KeySource::Keychain
                        } else {
                            KeySource::Env
                        }
                    );
                } else {
                    assert_eq!(
                        result.unwrap_err(),
                        CredentialError::InvalidValue(if from_store {
                            KeySource::Keychain
                        } else {
                            KeySource::Env
                        })
                    );
                }
            }
            for raw in ["two words", "a\u{1b}b", "a\u{85}b", "\u{a0}key\u{a0}"] {
                let store = FakeStore::default();
                *store.item.lock().unwrap() = from_store.then(|| raw.to_owned());
                let h = CredentialHelper::with_parts(store, move |_| {
                    Some(if from_store { CANARY } else { raw }.to_owned())
                });
                let e = h.lookup().unwrap_err();
                assert_eq!(
                    e,
                    CredentialError::InvalidValue(if from_store {
                        KeySource::Keychain
                    } else {
                        KeySource::Env
                    })
                );
                let text = format!("{e} {e:?} {}", h.status());
                assert!(!text.contains(raw));
                assert!(!text.contains(CANARY));
            }
        }
    }

    // traceability: F-059-UBI-05 - non-ASCII blank keychain values are invalid, not Missing, even with a valid env key
    #[test]
    fn non_ascii_blank_keychain_value_is_invalid_even_with_env() {
        for blank in ["\u{a0}", "\u{2003}", "\u{3000}", "\x0b"] {
            let store = FakeStore::default();
            *store.item.lock().unwrap() = Some(blank.to_owned());
            let h = helper(Some(CANARY), store);
            assert_eq!(
                h.lookup().unwrap_err(),
                CredentialError::InvalidValue(KeySource::Keychain),
                "input {blank:?} must not fall through to env"
            );
            assert_eq!(h.status(), KeyStatus::InvalidValue(KeySource::Keychain));
        }
    }

    // traceability: F-059-UBI-05 - absent keychain and absent env report Missing
    #[test]
    fn nothing_anywhere_is_missing() {
        assert_eq!(
            helper(None, FakeStore::default()).lookup().unwrap_err(),
            CredentialError::Missing
        );
        assert_eq!(
            helper(None, FakeStore::default()).status(),
            KeyStatus::Missing
        );
    }

    // F-059-UBI-02: canary appears in no Debug, Display, error or status text.
    #[test]
    fn canary_never_appears_in_debug_display_or_errors() {
        let store = FakeStore::default();
        let h = helper(Some(CANARY), store);
        let (key, source) = h.lookup().unwrap();
        let mut rendered = vec![
            format!("{key:?}"),
            format!("{:?}", h.lookup()),
            format!("{source:?}"),
            format!("{}", h.status()),
            format!("{:?}", h.status()),
        ];
        for why in [
            StoreError::Locked,
            StoreError::Platform,
            StoreError::BadData,
        ] {
            let s = FakeStore::default();
            *s.item.lock().unwrap() = Some(CANARY.into());
            *s.fail.lock().unwrap() = Some(why);
            let err = helper(None, s).lookup().unwrap_err();
            rendered.push(format!("{err} {err:?} {why} {why:?}"));
        }
        for text in rendered {
            assert!(!text.contains(CANARY), "canary leaked: {text}");
        }
        let status = FakeStore::default();
        *status.item.lock().unwrap() = Some(CANARY.into());
        assert!(!helper(None, status).status().to_string().contains(CANARY));
    }

    #[test]
    fn a_panic_message_while_holding_the_key_does_not_contain_it() {
        let key = ApiKey::new(CANARY.into());
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let held = &key;
            panic!("failed with {held:?}");
        }))
        .unwrap_err();
        let msg = caught.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(msg.contains("[REDACTED]") && !msg.contains(CANARY));
    }

    // traceability: untraced - store then lookup round trip; no lookup clause states helper persistence
    #[test]
    fn store_round_trips_through_the_helper() {
        let h = helper(None, FakeStore::default());
        h.store(&ApiKey::new(CANARY.into())).unwrap();
        assert_eq!(h.lookup().unwrap().1, KeySource::Keychain);
    }

    // The keyring wrapper itself, against keyring's own mock backend.
    // `set_default_credential_builder` is process-global; this is the only
    // test that creates a `keyring::Entry`, so nothing real is ever touched.
    #[test]
    fn keyring_wrapper_maps_entries_and_errors_without_leaking() {
        let store = KeyringStore::with_builder_allowing_ephemeral(
            &*keyring::mock::default_credential_builder(),
        );
        assert_eq!(store.get().unwrap().map(|k| k.expose().to_owned()), None);
        store.set(&ApiKey::new(CANARY.into())).unwrap();
        assert_eq!(store.get().unwrap().unwrap().expose(), CANARY);

        let cred = store.entry().get_credential();
        let mock: &keyring::mock::MockCredential = cred.downcast_ref().expect("mock credential");
        mock.set_error(keyring::Error::NoStorageAccess(Box::new(
            std::io::Error::other(format!("locked, key was {CANARY}")),
        )));
        let err = store.get().map(|_| ()).unwrap_err();
        assert_eq!(err, StoreError::Locked);
        assert!(
            !format!("{err} {err:?}").contains(CANARY),
            "platform text must not be forwarded"
        );
        mock.set_error(keyring::Error::PlatformFailure(Box::new(
            std::io::Error::other("boom"),
        )));
        assert_eq!(
            store.set(&ApiKey::new("x".into())).unwrap_err(),
            StoreError::Platform
        );
    }

    // traceability: untraced - stdin line shape for image-key set; this requirement does not state piped entry
    #[test]
    fn piped_entry_reads_one_line_and_rejects_bad_keys() {
        let ok = std::io::Cursor::new(format!("{CANARY}\n"));
        assert_eq!(read_key_from_reader(ok).unwrap().expose(), CANARY);
        let empty = std::io::Cursor::new("\n");
        assert_eq!(read_key_from_reader(empty).unwrap_err(), EntryError::Empty);
        let spaced = std::io::Cursor::new("two words\n");
        assert_eq!(
            read_key_from_reader(spaced).unwrap_err(),
            EntryError::BadCharacters
        );
        let long = std::io::Cursor::new(format!("{}\n", "k".repeat(MAX_KEY_CHARS + 1)));
        assert_eq!(read_key_from_reader(long).unwrap_err(), EntryError::TooLong);
    }

    // traceability: untraced - non-persistent backend refuses set; no lookup clause states backend persistence
    #[test]
    fn a_non_persistent_store_refuses_to_set_instead_of_pretending() {
        let store = KeyringStore::with_builder(&*keyring::mock::default_credential_builder());
        assert_eq!(
            store.set(&ApiKey::new(CANARY.into())).unwrap_err(),
            StoreError::NotPersistent
        );
        assert_eq!(store.get().unwrap_err(), StoreError::NotPersistent);
        assert!(StoreError::NotPersistent
            .to_string()
            .contains("does not persist"));
    }

    // traceability: untraced - compiled keyring builder persistence flag; no lookup clause states it
    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[test]
    fn the_compiled_platform_backend_is_persistent_not_the_mock() {
        let builder = keyring::default::default_credential_builder();
        assert!(
            is_persistent(&builder.persistence()),
            "default keyring backend is not persistent: platform feature missing?"
        );
        assert!(!is_persistent(
            &keyring::mock::default_credential_builder().persistence()
        ));
    }

    // traceability: untraced - stdin read stops at the length cap; this requirement does not state piped entry
    #[test]
    fn piped_entry_is_bounded_before_it_is_read_whole() {
        let endless = std::io::repeat(b'a');
        assert_eq!(
            read_key_from_reader(endless).unwrap_err(),
            EntryError::TooLong
        );
    }

    // traceability: untraced - P3-471-01/P3-471-04 format and bidi-control rejection across FakeStore and piped entry; F-059 in features.yaml is protected and does not state Cf/bidi credential rejection; real platform store remains unverified
    // mutant: is_rejected_key_char: replace `is_forbidden_display_char(c)` with `c.is_control()` so Unicode format and bidi-control characters are accepted
    #[test]
    fn unicode_format_and_bidi_controls_are_rejected_without_disclosure() {
        let forbidden = [
            // All 12 Unicode Bidi_Control characters:
            '\u{061C}', // ARABIC LETTER MARK
            '\u{200E}', // LEFT-TO-RIGHT MARK
            '\u{200F}', // RIGHT-TO-LEFT MARK
            '\u{202A}', // LEFT-TO-RIGHT EMBEDDING
            '\u{202B}', // RIGHT-TO-LEFT EMBEDDING
            '\u{202C}', // POP DIRECTIONAL FORMATTING
            '\u{202D}', // LEFT-TO-RIGHT OVERRIDE
            '\u{202E}', // RIGHT-TO-LEFT OVERRIDE
            '\u{2066}', // LEFT-TO-RIGHT ISOLATE
            '\u{2067}', // RIGHT-TO-LEFT ISOLATE
            '\u{2068}', // FIRST STRONG ISOLATE
            '\u{2069}', // POP DIRECTIONAL ISOLATE
            // Representative Unicode format (Cf) characters across every range:
            '\u{00AD}',  // SOFT HYPHEN
            '\u{0600}',  // ARABIC NUMBER SIGN
            '\u{06DD}',  // ARABIC END OF AYAH
            '\u{070F}',  // SYRIAC ABBREVIATION MARK
            '\u{0890}',  // ARABIC POUND MARK ABOVE
            '\u{08E2}',  // ARABIC DISPUTED END OF AYAH
            '\u{180E}',  // MONGOLIAN VOWEL SEPARATOR
            '\u{200B}',  // ZERO WIDTH SPACE
            '\u{200C}',  // ZERO WIDTH NON-JOINER
            '\u{200D}',  // ZERO WIDTH JOINER
            '\u{2060}',  // WORD JOINER
            '\u{2064}',  // INVISIBLE PLUS
            '\u{206A}',  // INHIBIT SYMMETRIC SWAPPING
            '\u{FEFF}',  // ZERO WIDTH NO-BREAK SPACE (BOM)
            '\u{FFF9}',  // INTERLINEAR ANNOTATION ANCHOR
            '\u{110BD}', // KAITHI NUMBER SIGN
            '\u{110CD}', // KAITHI NUMBER SIGN ABOVE
            '\u{13430}', // EGYPTIAN HIEROGLYPH VERTICAL JOINER
            '\u{1BCA0}', // SHORTHAND FORMAT LETTER OVERLAP
            '\u{1D173}', // MUSICAL SYMBOL BEGIN BEAM
            '\u{E0001}', // LANGUAGE TAG
            '\u{E0020}', // TAG SPACE
            '\u{E007F}', // CANCEL TAG
        ];

        for c in forbidden {
            for candidate in [format!("secret-prefix{c}secret-suffix"), c.to_string()] {
                for from_store in [false, true] {
                    let store = FakeStore::default();
                    *store.item.lock().unwrap() = from_store.then(|| candidate.clone());
                    let env_val = if from_store {
                        CANARY.to_owned()
                    } else {
                        candidate.clone()
                    };
                    let h = CredentialHelper::with_parts(store, move |_| Some(env_val.clone()));
                    let expected_source = if from_store {
                        KeySource::Keychain
                    } else {
                        KeySource::Env
                    };
                    let err = h.lookup().unwrap_err();
                    assert_eq!(
                        err,
                        CredentialError::InvalidValue(expected_source),
                        "char U+{:04X} from_store={from_store} must be rejected",
                        c as u32
                    );
                    let status = h.status();
                    assert_eq!(status, KeyStatus::InvalidValue(expected_source));
                    let rendered = format!("{err} {err:?} {status} {status:?}");
                    assert!(
                        !rendered.contains(&candidate),
                        "diagnostic leaked candidate for U+{:04X}: {rendered}",
                        c as u32
                    );
                    assert!(!rendered.contains("secret-prefix"));
                    assert!(!rendered.contains("secret-suffix"));
                    assert!(!rendered.contains(CANARY));
                }

                let cursor = std::io::Cursor::new(format!("{candidate}\n"));
                let entry_err = read_key_from_reader(cursor).unwrap_err();
                assert_eq!(
                    entry_err,
                    EntryError::BadCharacters,
                    "piped entry must reject char U+{:04X}",
                    c as u32
                );
                let entry_rendered = format!("{entry_err} {entry_err:?}");
                assert!(!entry_rendered.contains(&candidate));
                assert!(!entry_rendered.contains("secret-prefix"));
                assert!(!entry_rendered.contains("secret-suffix"));
            }
        }
    }

    // traceability: untraced - P3-471-02/P3-471-04 multibyte Unicode character count boundary at 511/512/513; F-059 in features.yaml is protected; uses FakeStore and piped reader only, leaving real platform store unverified
    // mutant: normalize_key/validate_entry: replace `text.chars().count() > MAX_KEY_CHARS` with `text.len() > MAX_KEY_CHARS` (or `MAX_KEY_CHARS + 1`) so multibyte keys at 511/512 chars fail or 513 chars pass
    #[test]
    fn multibyte_unicode_character_boundary_at_limit() {
        for sample in ['\u{00E9}', '\u{20AC}', '\u{1F511}'] {
            assert!(sample.len_utf8() >= 2);
            for count in [MAX_KEY_CHARS - 1, MAX_KEY_CHARS, MAX_KEY_CHARS + 1] {
                let candidate: String = std::iter::repeat_n(sample, count).collect();
                assert_eq!(candidate.chars().count(), count);
                assert!(
                    candidate.len() > MAX_KEY_CHARS,
                    "multibyte candidate at {count} chars must exceed {MAX_KEY_CHARS} UTF-8 bytes"
                );

                for from_store in [false, true] {
                    let store = FakeStore::default();
                    *store.item.lock().unwrap() = from_store.then(|| format!("  {candidate}\n"));
                    let env_val = if from_store {
                        CANARY.to_owned()
                    } else {
                        format!("  {candidate}\n")
                    };
                    let h = CredentialHelper::with_parts(store, move |_| Some(env_val.clone()));
                    let expected_source = if from_store {
                        KeySource::Keychain
                    } else {
                        KeySource::Env
                    };

                    if count <= MAX_KEY_CHARS {
                        let (key, source) = h.lookup().unwrap();
                        assert_eq!(source, expected_source);
                        assert_eq!(key.expose().chars().count(), count);
                        assert_eq!(key.expose(), candidate);
                        assert_eq!(h.status(), KeyStatus::Configured(expected_source));
                    } else {
                        let err = h.lookup().unwrap_err();
                        assert_eq!(err, CredentialError::InvalidValue(expected_source));
                        let status = h.status();
                        assert_eq!(status, KeyStatus::InvalidValue(expected_source));
                        let rendered = format!("{err} {err:?} {status} {status:?}");
                        assert!(!rendered.contains(&candidate));
                        assert!(!rendered.contains(CANARY));
                    }
                }

                let cursor = std::io::Cursor::new(format!("{candidate}\n"));
                let entry_res = read_key_from_reader(cursor);
                if count <= MAX_KEY_CHARS {
                    let key = entry_res.unwrap();
                    assert_eq!(key.expose().chars().count(), count);
                    assert_eq!(key.expose(), candidate);
                } else {
                    let entry_err = entry_res.unwrap_err();
                    assert_eq!(entry_err, EntryError::TooLong);
                    let rendered = format!("{entry_err} {entry_err:?}");
                    assert!(!rendered.contains(&candidate));
                }
            }
        }
    }

    // traceability: untraced - P3-471-03/P3-471-04 unavailable-keychain diagnostic fallback guidance using FakeStore and keyring::mock only; F-059 in features.yaml is protected; real platform store remains unverified
    // mutant: StoreError::fallback_policy_guidance: omit EDITXR_IMAGE_API_KEY fallback policy text and return only `"repair or unlock the credential store"`
    #[test]
    fn unavailable_keychain_diagnostic_explains_fallback_policy() {
        for why in [StoreError::Platform, StoreError::NotPersistent] {
            for env in [None, Some("   ")] {
                let store = FakeStore::default();
                *store.item.lock().unwrap() = Some(CANARY.to_owned());
                *store.fail.lock().unwrap() = Some(why);
                let h = helper(env, store);
                let err = h.lookup().unwrap_err();
                assert_eq!(err, CredentialError::KeychainUnavailable(why));
                let err_text = err.to_string();
                assert!(
                    err_text.contains("repair or unlock the credential store"),
                    "missing repair/unlock guidance: {err_text}"
                );
                assert!(
                    err_text.contains(ENV_VAR)
                        && err_text.contains("permitted environment fallback"),
                    "missing permitted fallback guidance: {err_text}"
                );
                assert!(!err_text.contains(CANARY));

                let status = h.status();
                assert_eq!(status, KeyStatus::KeychainUnavailable(why));
                let status_text = status.to_string();
                assert!(
                    status_text.contains("repair or unlock the credential store"),
                    "missing repair/unlock guidance in status: {status_text}"
                );
                assert!(
                    status_text.contains(ENV_VAR)
                        && status_text.contains("permitted environment fallback"),
                    "missing permitted fallback guidance in status: {status_text}"
                );
                assert!(!status_text.contains(CANARY));
            }
        }

        // Also exercise the non-persistent keyring::mock builder directly (never the real OS keychain).
        let mock_store = KeyringStore::with_builder(&*keyring::mock::default_credential_builder());
        let mock_helper = CredentialHelper::with_parts(mock_store, |_| None);
        let mock_err = mock_helper.lookup().unwrap_err();
        assert_eq!(
            mock_err,
            CredentialError::KeychainUnavailable(StoreError::NotPersistent)
        );
        assert!(mock_err.to_string().contains(ENV_VAR));
        assert!(mock_helper.status().to_string().contains(ENV_VAR));

        // Locked or corrupt stores fail closed and state that environment fallback is not permitted.
        for why in [StoreError::Locked, StoreError::BadData] {
            let store = FakeStore::default();
            *store.item.lock().unwrap() = Some(CANARY.to_owned());
            *store.fail.lock().unwrap() = Some(why);
            let h = helper(None, store);
            let err_text = h.lookup().unwrap_err().to_string();
            let status_text = h.status().to_string();
            for text in [&err_text, &status_text] {
                assert!(text.contains("repair or unlock the credential store"));
                assert!(text.contains(ENV_VAR));
                assert!(text.contains("environment fallback is not permitted"));
                assert!(!text.contains("instead"));
                assert!(!text.contains(CANARY));
            }
        }
    }
}
