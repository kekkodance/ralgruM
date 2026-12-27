#[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
use dirs as _;
#[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
use zbus as _;

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
use sha2::{Digest as _, Sha256};
use std::fmt;

const MAGIC: &[u8; 8] = b"RLGSESS1";
const VERSION: u16 = 1;
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
const VERSION_KEYED: u16 = 2;
const HEADER_LEN: usize = MAGIC.len() + 2 + 2 + 4;
const MAX_PLAINTEXT_LEN: usize = 64 * 1024;
const MAX_PROTECTED_LEN: usize = 256 * 1024;
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
const KEYED_KEY_LEN: usize = 32;
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
const KEYED_NONCE_LEN: usize = 16;
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
const KEYED_TAG_LEN: usize = 32;
#[cfg(any(windows, test, feature = "test-support"))]
const APP_ENTROPY: &[u8] = b"ralgruM account session v1";

#[cfg(all(windows, test))]
type BeforeFree = Box<dyn FnOnce(&[u8])>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtectionError {
    #[cfg(all(not(windows), not(any(test, feature = "test-support"))))]
    Unavailable,
    InvalidEnvelope,
    TooLarge,
    #[cfg(any(
        windows,
        all(target_os = "linux", not(any(test, feature = "test-support")))
    ))]
    Platform,
}

impl fmt::Display for ProtectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            #[cfg(all(not(windows), not(any(test, feature = "test-support"))))]
            Self::Unavailable => "account session protection is unavailable",
            Self::InvalidEnvelope => "account session protection envelope is invalid",
            Self::TooLarge => "account session protection payload is too large",
            #[cfg(any(
                windows,
                all(target_os = "linux", not(any(test, feature = "test-support")))
            ))]
            Self::Platform => "account session protection failed",
        })
    }
}

impl std::error::Error for ProtectionError {}

pub fn protect(plaintext: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT_LEN {
        return Err(ProtectionError::TooLarge);
    }

    #[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
    {
        protect_linux(plaintext)
    }

    #[cfg(not(all(target_os = "linux", not(any(test, feature = "test-support")))))]
    {
        let protected = protect_platform(plaintext)?;
        build_envelope(VERSION, &protected)
    }
}

pub fn unprotect(envelope: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    let (version, payload) = parse_envelope(envelope)?;
    #[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
    let mut plaintext = unprotect_linux(version, envelope, payload)?;
    #[cfg(not(all(target_os = "linux", not(any(test, feature = "test-support")))))]
    let mut plaintext = {
        if version != VERSION {
            return Err(ProtectionError::InvalidEnvelope);
        }
        unprotect_platform(payload)?
    };
    if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT_LEN {
        wipe(&mut plaintext);
        return Err(ProtectionError::TooLarge);
    }
    Ok(plaintext)
}

#[cfg(not(all(target_os = "linux", not(any(test, feature = "test-support")))))]
fn build_envelope(version: u16, protected: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    if protected.is_empty() || protected.len() > MAX_PROTECTED_LEN {
        return Err(ProtectionError::TooLarge);
    }
    let protected_len = u32::try_from(protected.len()).map_err(|_| ProtectionError::TooLarge)?;
    let mut envelope = Vec::with_capacity(HEADER_LEN + protected.len());
    envelope.extend_from_slice(MAGIC);
    envelope.extend_from_slice(&version.to_le_bytes());
    envelope.extend_from_slice(&0_u16.to_le_bytes());
    envelope.extend_from_slice(&protected_len.to_le_bytes());
    envelope.extend_from_slice(protected);
    Ok(envelope)
}

pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn parse_envelope(envelope: &[u8]) -> Result<(u16, &[u8]), ProtectionError> {
    if envelope.len() < HEADER_LEN || envelope.len() > HEADER_LEN + MAX_PROTECTED_LEN {
        return Err(ProtectionError::InvalidEnvelope);
    }
    if &envelope[..MAGIC.len()] != MAGIC {
        return Err(ProtectionError::InvalidEnvelope);
    }
    let version_offset = MAGIC.len();
    let version = u16::from_le_bytes(
        envelope[version_offset..version_offset + 2]
            .try_into()
            .expect("version header has a fixed width"),
    );
    #[cfg(any(
        all(target_os = "linux", not(any(test, feature = "test-support"))),
        test
    ))]
    let version_supported = version == VERSION || version == VERSION_KEYED;
    #[cfg(not(any(
        all(target_os = "linux", not(any(test, feature = "test-support"))),
        test
    )))]
    let version_supported = version == VERSION;
    if !version_supported {
        return Err(ProtectionError::InvalidEnvelope);
    }
    let reserved_offset = version_offset + 2;
    if envelope[reserved_offset..reserved_offset + 2] != [0, 0] {
        return Err(ProtectionError::InvalidEnvelope);
    }
    let length_offset = reserved_offset + 2;
    let length = u32::from_le_bytes(
        envelope[length_offset..length_offset + 4]
            .try_into()
            .expect("payload length header has a fixed width"),
    ) as usize;
    if length == 0 || length > MAX_PROTECTED_LEN || HEADER_LEN + length != envelope.len() {
        return Err(ProtectionError::InvalidEnvelope);
    }
    Ok((version, &envelope[HEADER_LEN..]))
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn derive_subkey(domain: &[u8], master_key: &[u8; KEYED_KEY_LEN]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(master_key);
    hash.finalize().into()
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn hmac_sha256(key: &[u8; 32], chunks: &[&[u8]]) -> [u8; 32] {
    let mut inner_pad = [0x36_u8; 64];
    let mut outer_pad = [0x5c_u8; 64];
    for (index, &byte) in key.iter().enumerate() {
        inner_pad[index] ^= byte;
        outer_pad[index] ^= byte;
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    for chunk in chunks {
        inner.update(chunk);
    }
    let mut inner_digest: [u8; 32] = inner.finalize().into();

    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    let tag: [u8; 32] = outer.finalize().into();

    wipe(&mut inner_pad);
    wipe(&mut outer_pad);
    wipe(&mut inner_digest);
    tag
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8; KEYED_NONCE_LEN], data: &mut [u8]) {
    for (block_index, chunk) in data.chunks_mut(32).enumerate() {
        let counter = u32::try_from(block_index).expect("bounded session fits in u32 blocks");
        let mut hash = Sha256::new();
        hash.update(enc_key);
        hash.update(nonce);
        hash.update(counter.to_le_bytes());
        let mut keystream: [u8; 32] = hash.finalize().into();
        for (byte, mask) in chunk.iter_mut().zip(keystream.iter()) {
            *byte ^= *mask;
        }
        wipe(&mut keystream);
    }
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn random_bytes_32() -> [u8; KEYED_KEY_LEN] {
    let mut hash = Sha256::new();
    hash.update(uuid::Uuid::new_v4().as_bytes());
    hash.update(uuid::Uuid::new_v4().as_bytes());
    hash.update(uuid::Uuid::new_v4().as_bytes());
    hash.finalize().into()
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn random_nonce() -> [u8; KEYED_NONCE_LEN] {
    let mut digest = random_bytes_32();
    let mut nonce = [0_u8; KEYED_NONCE_LEN];
    nonce.copy_from_slice(&digest[..KEYED_NONCE_LEN]);
    wipe(&mut digest);
    nonce
}

/// Seals `plaintext` into a `VERSION_KEYED` envelope using a static 32-byte
/// master key stored in the system keyring. Encrypt-then-MAC (SHA-256 CTR +
/// HMAC-SHA256) authenticates the full envelope header, nonce, and ciphertext
/// without mutating the keyring on every session save.
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn seal_keyed(
    plaintext: &[u8],
    master_key: &[u8; KEYED_KEY_LEN],
) -> Result<Vec<u8>, ProtectionError> {
    if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT_LEN {
        return Err(ProtectionError::TooLarge);
    }
    let nonce = random_nonce();
    let mut enc_key = derive_subkey(b"ralgruM-session-v2-enc\0", master_key);
    let mut mac_key = derive_subkey(b"ralgruM-session-v2-mac\0", master_key);

    let mut ciphertext = plaintext.to_vec();
    xor_keystream(&enc_key, &nonce, &mut ciphertext);

    let payload_len = KEYED_NONCE_LEN + ciphertext.len() + KEYED_TAG_LEN;
    let payload_len_u32 = u32::try_from(payload_len).map_err(|_| ProtectionError::TooLarge)?;
    let mut header = [0_u8; HEADER_LEN];
    header[..MAGIC.len()].copy_from_slice(MAGIC);
    header[MAGIC.len()..MAGIC.len() + 2].copy_from_slice(&VERSION_KEYED.to_le_bytes());
    header[MAGIC.len() + 4..HEADER_LEN].copy_from_slice(&payload_len_u32.to_le_bytes());

    let tag = hmac_sha256(&mac_key, &[&header, &nonce, &ciphertext]);
    wipe(&mut enc_key);
    wipe(&mut mac_key);

    let mut envelope = Vec::with_capacity(HEADER_LEN + payload_len);
    envelope.extend_from_slice(&header);
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&ciphertext);
    envelope.extend_from_slice(&tag);
    Ok(envelope)
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn open_keyed(
    envelope: &[u8],
    payload: &[u8],
    master_key: &[u8; KEYED_KEY_LEN],
) -> Result<Vec<u8>, ProtectionError> {
    if payload.len() <= KEYED_NONCE_LEN + KEYED_TAG_LEN {
        return Err(ProtectionError::InvalidEnvelope);
    }
    let nonce: [u8; KEYED_NONCE_LEN] = payload[..KEYED_NONCE_LEN]
        .try_into()
        .expect("nonce slice has fixed width");
    let tag_offset = payload.len() - KEYED_TAG_LEN;
    let ciphertext = &payload[KEYED_NONCE_LEN..tag_offset];
    let tag = &payload[tag_offset..];
    if ciphertext.is_empty() || ciphertext.len() > MAX_PLAINTEXT_LEN {
        return Err(ProtectionError::TooLarge);
    }

    let mut enc_key = derive_subkey(b"ralgruM-session-v2-enc\0", master_key);
    let mut mac_key = derive_subkey(b"ralgruM-session-v2-mac\0", master_key);
    let expected_tag = hmac_sha256(&mac_key, &[&envelope[..HEADER_LEN], &nonce, ciphertext]);
    wipe(&mut mac_key);

    if !constant_time_eq(tag, &expected_tag) {
        wipe(&mut enc_key);
        return Err(ProtectionError::InvalidEnvelope);
    }

    let mut plaintext = ciphertext.to_vec();
    xor_keystream(&enc_key, &nonce, &mut plaintext);
    wipe(&mut enc_key);
    Ok(plaintext)
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SecretServiceAction {
    Ready,
    ActivateKdeCompat,
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn secret_service_action(secrets_owned: bool, activatable_names: &[String]) -> SecretServiceAction {
    if secrets_owned
        || activatable_names
            .iter()
            .any(|name| name == "org.freedesktop.secrets")
    {
        return SecretServiceAction::Ready;
    }
    if activatable_names
        .iter()
        .any(|name| name == "org.kde.secretservicecompat")
    {
        return SecretServiceAction::ActivateKdeCompat;
    }
    SecretServiceAction::Ready
}

#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn kwallet_needs_setup(setup_script: &std::path::Path, data_dir: &std::path::Path) -> bool {
    setup_script.is_file() && !data_dir.join("kwalletd").join("kdewallet.kwl").is_file()
}

/// On SteamOS nested desktop (`steamos-nested-desktop`), Plasma runs under
/// `dbus-run-session` with `XDG_RUNTIME_DIR=/run/user/<uid>/nested_plasma`
/// and a private `/tmp/dbus-*` session bus while the host user's systemd bus
/// remains at `/run/user/<uid>/bus`. Using that parent bus for Secret Service
/// lets VR mode and nested Desktop mode share one `ksecretd` instance instead
/// of diverging in-memory wallet caches across two separate D-Bus sessions.
#[cfg(any(
    all(target_os = "linux", not(any(test, feature = "test-support"))),
    test
))]
fn parent_runtime_bus_address(
    xdg_runtime_dir: Option<&std::path::Path>,
    session_bus: Option<&str>,
) -> Option<String> {
    let runtime_dir = xdg_runtime_dir?;
    let parent_bus = runtime_dir.parent()?.join("bus");
    #[cfg(unix)]
    let is_bus_socket = {
        use std::os::unix::fs::FileTypeExt as _;
        std::fs::metadata(&parent_bus)
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false)
    };
    #[cfg(not(unix))]
    let is_bus_socket = parent_bus.exists();
    if !is_bus_socket {
        return None;
    }
    let parent_bus_str = parent_bus.to_str()?;
    let address = format!("unix:path={parent_bus_str}");
    if session_bus.is_some_and(|current| current.trim() == address) {
        return None;
    }
    Some(address)
}

#[cfg(windows)]
fn protect_platform(plaintext: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(|_| ProtectionError::TooLarge)?,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: APP_ENTROPY.len() as u32,
        pbData: APP_ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let result = unsafe {
        CryptProtectData(
            &input,
            windows::core::PCWSTR::null(),
            Some(&entropy as *const _),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    let _output_guard = unsafe { DpapiBufferGuard::new(output.pbData, output.cbData as usize) };
    if result.is_err() {
        return Err(ProtectionError::Platform);
    }
    if output.pbData.is_null() || output.cbData == 0 || output.cbData as usize > MAX_PROTECTED_LEN {
        return Err(ProtectionError::Platform);
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    Ok(bytes.to_vec())
}

#[cfg(windows)]
fn unprotect_platform(protected: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(protected.len()).map_err(|_| ProtectionError::TooLarge)?,
        pbData: protected.as_ptr() as *mut u8,
    };
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: APP_ENTROPY.len() as u32,
        pbData: APP_ENTROPY.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let result = unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy as *const _),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    let _output_guard = unsafe { DpapiBufferGuard::new(output.pbData, output.cbData as usize) };
    if result.is_err() {
        return Err(ProtectionError::Platform);
    }
    if output.pbData.is_null() || output.cbData == 0 || output.cbData as usize > MAX_PLAINTEXT_LEN {
        return Err(ProtectionError::Platform);
    }
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
    Ok(bytes.to_vec())
}

#[cfg(windows)]
struct DpapiBufferGuard {
    pointer: *mut u8,
    length: usize,
    #[cfg(test)]
    before_free: Option<BeforeFree>,
}

#[cfg(windows)]
impl DpapiBufferGuard {
    /// Takes ownership of the full allocation returned by DPAPI.
    ///
    /// # Safety
    /// A non-null pointer must own `length` initialized bytes allocated by the
    /// Windows local allocator, with no other owner or outstanding references.
    unsafe fn new(pointer: *mut u8, length: usize) -> Self {
        Self {
            pointer,
            length,
            #[cfg(test)]
            before_free: None,
        }
    }
}

#[cfg(windows)]
impl Drop for DpapiBufferGuard {
    fn drop(&mut self) {
        if !self.pointer.is_null() {
            if self.length != 0 {
                let bytes = unsafe { std::slice::from_raw_parts_mut(self.pointer, self.length) };
                wipe(bytes);
                #[cfg(test)]
                if let Some(before_free) = self.before_free.take() {
                    before_free(bytes);
                }
            }
            use windows::Win32::Foundation::{HLOCAL, LocalFree};
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.pointer.cast())));
            }
        }
    }
}

/// Linux uses the desktop's Secret Service (through the keyring crate) to keep
/// the session key outside the app's own files.
///
/// On SteamOS (KDE Plasma 6 / KF6 KWallet), there is no `org.freedesktop.secrets`
/// D-Bus activation file: Plasma Desktop starts `/usr/bin/ksecretd`, which then
/// claims `org.freedesktop.secrets`, while gamescope/VR sessions run on the main
/// user bus where nothing starts `ksecretd` automatically. Activating
/// `org.kde.secretservicecompat` starts `ksecretd` on that bus too so saved
/// sessions work identically in VR and Desktop modes.
///
/// New saves store a static 32-byte master key once under `"ralgruM"/"session-key"`
/// and write an authenticated `VERSION_KEYED` (v2) envelope to disk, so updating
/// tokens never has to rewrite the wallet (preventing split-brain between
/// nested Plasma and gamescope `ksecretd` instances). Legacy `VERSION` (v1)
/// envelopes stored with `"ralgruM"/"session"` remain readable for seamless
/// migration.
#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
const LINUX_KEYRING_SERVICE: &str = "ralgruM";
#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
const LINUX_KEYRING_LEGACY_USER: &str = "session";
#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
const LINUX_KEYRING_MASTER_USER: &str = "session-key";
#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
const STEAMOS_SETUP_KWALLET: &str = "/usr/bin/steamos-setup-kwallet";

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn prepare_steamos_kwallet_if_needed() {
    let script = std::path::Path::new(STEAMOS_SETUP_KWALLET);
    let Some(data_dir) = dirs::data_dir() else {
        return;
    };
    if !kwallet_needs_setup(script, &data_dir) {
        return;
    }
    match std::process::Command::new(script)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {
            crate::diagnostics::event("INFO", "initialized default SteamOS KWallet");
        }
        Ok(status) => {
            crate::diagnostics::event(
                "WARN",
                format!("steamos-setup-kwallet exited with status {status}"),
            );
        }
        Err(error) => {
            crate::diagnostics::event(
                "WARN",
                format!("could not run steamos-setup-kwallet: {error}"),
            );
        }
    }
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
async fn ensure_secret_service_on(connection: &zbus::Connection) -> Result<(), String> {
    let secrets_owned: bool = connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &("org.freedesktop.secrets",),
        )
        .await
        .map_err(|error| format!("NameHasOwner failed: {error}"))?
        .body()
        .deserialize()
        .map_err(|error| format!("NameHasOwner reply invalid: {error}"))?;
    if secrets_owned {
        return Ok(());
    }
    let activatable: Vec<String> = connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListActivatableNames",
            &(),
        )
        .await
        .map_err(|error| format!("ListActivatableNames failed: {error}"))?
        .body()
        .deserialize()
        .map_err(|error| format!("ListActivatableNames reply invalid: {error}"))?;
    if secret_service_action(secrets_owned, &activatable) != SecretServiceAction::ActivateKdeCompat
    {
        return Ok(());
    }

    prepare_steamos_kwallet_if_needed();
    let _: u32 = connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "StartServiceByName",
            &("org.kde.secretservicecompat", 0_u32),
        )
        .await
        .map_err(|error| {
            format!("StartServiceByName(org.kde.secretservicecompat) failed: {error}")
        })?
        .body()
        .deserialize()
        .map_err(|error| format!("StartServiceByName reply invalid: {error}"))?;

    for _ in 0..80 {
        let owned: bool = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &("org.freedesktop.secrets",),
            )
            .await
            .map_err(|error| format!("NameHasOwner poll failed: {error}"))?
            .body()
            .deserialize()
            .map_err(|error| format!("NameHasOwner poll reply invalid: {error}"))?;
        if owned {
            crate::diagnostics::event(
                "INFO",
                "activated org.kde.secretservicecompat for Secret Service",
            );
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    Err("timed out waiting for org.freedesktop.secrets after activating ksecretd".to_owned())
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn ensure_secret_service() {
    let result: Result<(), String> = zbus::block_on(async {
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| format!("session bus unavailable: {error}"))?;
        ensure_secret_service_on(&connection).await
    });

    if let Err(error) = result {
        crate::diagnostics::event(
            "WARN",
            format!("could not prepare Secret Service on D-Bus: {error}"),
        );
    }
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn host_secret_bus_address() -> Option<String> {
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
    let session_bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
    parent_runtime_bus_address(runtime_dir.as_deref(), session_bus.as_deref())
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
async fn complete_secret_prompt(
    connection: &zbus::Connection,
    prompt_path: &zbus::OwnedObjectPath,
) -> Result<(), String> {
    use futures::StreamExt as _;

    let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(connection)
        .destination("org.freedesktop.secrets")
        .path(prompt_path.as_str())
        .interface("org.freedesktop.Secret.Prompt")
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("Secret Service Prompt proxy failed: {error}"))?;
    let mut completed = proxy
        .receive_signal("Completed")
        .await
        .map_err(|error| format!("Secret Service Prompt subscription failed: {error}"))?;
    proxy
        .call_method("Prompt", &("",))
        .await
        .map_err(|error| format!("Secret Service Prompt call failed: {error}"))?;
    let message = completed
        .next()
        .await
        .ok_or_else(|| "Secret Service Prompt stream closed before completion".to_owned())?;
    let (dismissed, _): (bool, zbus::OwnedVariant) = message
        .body()
        .deserialize()
        .map_err(|error| format!("Secret Service Prompt Completed payload invalid: {error}"))?;
    if dismissed {
        return Err("Secret Service Prompt was dismissed".to_owned());
    }
    Ok(())
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
async fn unlock_secret_object(
    connection: &zbus::Connection,
    object_path: &zbus::OwnedObjectPath,
) -> Result<(), String> {
    let (_, prompt_path): (Vec<zbus::OwnedObjectPath>, zbus::OwnedObjectPath) = connection
        .call_method(
            Some("org.freedesktop.secrets"),
            "/org/freedesktop/secrets",
            Some("org.freedesktop.Secret.Service"),
            "Unlock",
            &(vec![object_path.clone()],),
        )
        .await
        .map_err(|error| format!("Secret Service Unlock failed: {error}"))?
        .body()
        .deserialize()
        .map_err(|error| format!("Secret Service Unlock reply invalid: {error}"))?;
    if prompt_path.as_str() != "/" {
        complete_secret_prompt(connection, &prompt_path).await?;
    }
    Ok(())
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn secret_service_get_on_bus(address: &str, user: &str) -> Result<Option<String>, String> {
    zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .map_err(|error| format!("host session bus connection failed: {error}"))?;
        ensure_secret_service_on(&connection).await?;
        let (_, session_path): (zbus::OwnedVariant, zbus::OwnedObjectPath) = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "OpenSession",
                &("plain", zbus::Variant::from("")),
            )
            .await
            .map_err(|error| format!("Secret Service OpenSession failed: {error}"))?
            .body()
            .deserialize()
            .map_err(|error| format!("Secret Service OpenSession reply invalid: {error}"))?;
        let attributes = std::collections::HashMap::from([
            ("service", LINUX_KEYRING_SERVICE),
            ("username", user),
            ("target", "default"),
        ]);
        let (unlocked, locked): (Vec<zbus::OwnedObjectPath>, Vec<zbus::OwnedObjectPath>) =
            connection
                .call_method(
                    Some("org.freedesktop.secrets"),
                    "/org/freedesktop/secrets",
                    Some("org.freedesktop.Secret.Service"),
                    "SearchItems",
                    &(attributes,),
                )
                .await
                .map_err(|error| format!("Secret Service SearchItems failed: {error}"))?
                .body()
                .deserialize()
                .map_err(|error| format!("Secret Service SearchItems reply invalid: {error}"))?;
        let (item_path, needs_unlock) = if let Some(path) = unlocked.into_iter().next() {
            (path, false)
        } else if let Some(path) = locked.into_iter().next() {
            (path, true)
        } else {
            return Ok(None);
        };
        if needs_unlock {
            unlock_secret_object(&connection, &item_path).await?;
        }
        let (_, _, mut secret_bytes, _): (zbus::OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
            connection
                .call_method(
                    Some("org.freedesktop.secrets"),
                    item_path.as_str(),
                    Some("org.freedesktop.Secret.Item"),
                    "GetSecret",
                    &(&session_path,),
                )
                .await
                .map_err(|error| format!("Secret Service GetSecret failed: {error}"))?
                .body()
                .deserialize()
                .map_err(|error| format!("Secret Service GetSecret reply invalid: {error}"))?;
        let decoded = String::from_utf8(secret_bytes.clone());
        wipe(&mut secret_bytes);
        decoded
            .map(Some)
            .map_err(|error| format!("Secret Service secret is not UTF-8: {error}"))
    })
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn secret_service_set_on_bus(address: &str, user: &str, value: &str) -> Result<(), String> {
    zbus::block_on(async {
        let connection = zbus::connection::Builder::address(address)
            .build()
            .await
            .map_err(|error| format!("host session bus connection failed: {error}"))?;
        ensure_secret_service_on(&connection).await?;
        let (_, session_path): (zbus::OwnedVariant, zbus::OwnedObjectPath) = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                "/org/freedesktop/secrets",
                Some("org.freedesktop.Secret.Service"),
                "OpenSession",
                &("plain", zbus::Variant::from("")),
            )
            .await
            .map_err(|error| format!("Secret Service OpenSession failed: {error}"))?
            .body()
            .deserialize()
            .map_err(|error| format!("Secret Service OpenSession reply invalid: {error}"))?;
        let collection_path =
            zbus::OwnedObjectPath::try_from("/org/freedesktop/secrets/aliases/default")
                .map_err(|error| format!("invalid default collection path: {error}"))?;
        let collection_proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(&connection)
            .destination("org.freedesktop.secrets")
            .path(collection_path.as_str())
            .interface("org.freedesktop.Secret.Collection")
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|error| format!("Secret Service Collection proxy failed: {error}"))?;
        if collection_proxy
            .get_property::<bool>("Locked")
            .await
            .unwrap_or(true)
        {
            unlock_secret_object(&connection, &collection_path).await?;
        }
        let label = format!("{user}@{LINUX_KEYRING_SERVICE}:default");
        let attributes = std::collections::HashMap::from([
            ("service", LINUX_KEYRING_SERVICE),
            ("username", user),
            ("target", "default"),
            ("application", "rust-keyring"),
        ]);
        let properties = std::collections::HashMap::from([
            (
                "org.freedesktop.Secret.Item.Label",
                zbus::Variant::from(label.as_str()),
            ),
            (
                "org.freedesktop.Secret.Item.Attributes",
                zbus::Variant::from(attributes),
            ),
        ]);
        let secret = (&session_path, &[] as &[u8], value.as_bytes(), "text/plain");
        let (_, prompt_path): (zbus::OwnedObjectPath, zbus::OwnedObjectPath) = connection
            .call_method(
                Some("org.freedesktop.secrets"),
                collection_path.as_str(),
                Some("org.freedesktop.Secret.Collection"),
                "CreateItem",
                &(properties, secret, true),
            )
            .await
            .map_err(|error| format!("Secret Service CreateItem failed: {error}"))?
            .body()
            .deserialize()
            .map_err(|error| format!("Secret Service CreateItem reply invalid: {error}"))?;
        if prompt_path.as_str() != "/" {
            complete_secret_prompt(&connection, &prompt_path).await?;
        }
        Ok(())
    })
}

#[cfg(all(target_os = "linux", any(not(feature = "test-support"), test)))]
fn is_missing_keyring_entry(error: &keyring::Error) -> bool {
    matches!(error, keyring::Error::NoEntry)
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn load_or_create_linux_master_key() -> Result<[u8; KEYED_KEY_LEN], ProtectionError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use keyring::Entry;

    if let Some(host_bus) = host_secret_bus_address() {
        match secret_service_get_on_bus(&host_bus, LINUX_KEYRING_MASTER_USER) {
            Ok(Some(stored)) => return decode_master_key(&stored),
            Ok(None) => {
                let mut key = random_bytes_32();
                let mut encoded = STANDARD.encode(key).into_bytes();
                let write_result = std::str::from_utf8(&encoded)
                    .map_err(|_| "master key encoding is not UTF-8".to_owned())
                    .and_then(|value| {
                        secret_service_set_on_bus(&host_bus, LINUX_KEYRING_MASTER_USER, value)
                    });
                wipe(&mut encoded);
                match write_result {
                    Ok(()) => return Ok(key),
                    Err(error) => {
                        wipe(&mut key);
                        crate::diagnostics::event(
                            "WARN",
                            format!("host bus Secret Service write failed, falling back: {error}"),
                        );
                    }
                }
            }
            Err(error) => {
                crate::diagnostics::event(
                    "WARN",
                    format!("host bus Secret Service read failed, falling back: {error}"),
                );
            }
        }
    }

    ensure_secret_service();
    let entry = Entry::new(LINUX_KEYRING_SERVICE, LINUX_KEYRING_MASTER_USER).map_err(|error| {
        crate::diagnostics::event(
            "WARN",
            format!("account session keyring entry creation failed: {error}"),
        );
        ProtectionError::Unavailable
    })?;

    match entry.get_password() {
        Ok(stored) => decode_master_key(&stored),
        Err(error) if is_missing_keyring_entry(&error) => {
            let mut key = random_bytes_32();
            let mut encoded = STANDARD.encode(key).into_bytes();
            let write_result = std::str::from_utf8(&encoded)
                .map_err(|_| keyring::Error::Invalid("master key".into(), "not UTF-8".into()))
                .and_then(|value| entry.set_password(value));
            wipe(&mut encoded);
            if let Err(error) = write_result {
                wipe(&mut key);
                crate::diagnostics::event(
                    "WARN",
                    format!("account session keyring write failed: {error}"),
                );
                return Err(ProtectionError::Unavailable);
            }
            Ok(key)
        }
        Err(error) => {
            crate::diagnostics::event(
                "WARN",
                format!("account session keyring read failed: {error}"),
            );
            Err(ProtectionError::Unavailable)
        }
    }
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn load_linux_master_key() -> Result<[u8; KEYED_KEY_LEN], ProtectionError> {
    use keyring::Entry;

    if let Some(host_bus) = host_secret_bus_address() {
        match secret_service_get_on_bus(&host_bus, LINUX_KEYRING_MASTER_USER) {
            Ok(Some(stored)) => return decode_master_key(&stored),
            Ok(None) => {}
            Err(error) => {
                crate::diagnostics::event(
                    "WARN",
                    format!("host bus Secret Service read failed, falling back: {error}"),
                );
            }
        }
    }

    ensure_secret_service();
    let entry = Entry::new(LINUX_KEYRING_SERVICE, LINUX_KEYRING_MASTER_USER).map_err(|error| {
        crate::diagnostics::event(
            "WARN",
            format!("account session keyring entry creation failed: {error}"),
        );
        ProtectionError::Unavailable
    })?;
    let stored = entry.get_password().map_err(|error| {
        crate::diagnostics::event(
            "WARN",
            format!("account session keyring read failed: {error}"),
        );
        ProtectionError::Unavailable
    })?;
    decode_master_key(&stored)
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn decode_master_key(stored: &str) -> Result<[u8; KEYED_KEY_LEN], ProtectionError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let mut decoded = STANDARD.decode(stored.trim()).map_err(|error| {
        crate::diagnostics::event(
            "WARN",
            format!("account session keyring key could not be decoded: {error}"),
        );
        ProtectionError::Platform
    })?;
    if decoded.len() != KEYED_KEY_LEN {
        wipe(&mut decoded);
        crate::diagnostics::event(
            "WARN",
            "account session keyring key has an unexpected length",
        );
        return Err(ProtectionError::Platform);
    }
    let mut key = [0_u8; KEYED_KEY_LEN];
    key.copy_from_slice(&decoded);
    wipe(&mut decoded);
    Ok(key)
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn protect_linux(plaintext: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    let mut master_key = load_or_create_linux_master_key()?;
    let result = seal_keyed(plaintext, &master_key);
    wipe(&mut master_key);
    result
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn unprotect_linux(
    version: u16,
    envelope: &[u8],
    payload: &[u8],
) -> Result<Vec<u8>, ProtectionError> {
    match version {
        VERSION => unprotect_linux_legacy(payload),
        VERSION_KEYED => {
            let mut master_key = load_linux_master_key()?;
            let result = open_keyed(envelope, payload, &master_key);
            wipe(&mut master_key);
            result
        }
        _ => Err(ProtectionError::InvalidEnvelope),
    }
}

#[cfg(all(target_os = "linux", not(any(test, feature = "test-support"))))]
fn unprotect_linux_legacy(protected: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use keyring::Entry;

    let stored = if let Some(host_bus) = host_secret_bus_address() {
        match secret_service_get_on_bus(&host_bus, LINUX_KEYRING_LEGACY_USER) {
            Ok(Some(value)) => Some(value),
            Ok(None) => None,
            Err(error) => {
                crate::diagnostics::event(
                    "WARN",
                    format!("host bus legacy Secret Service read failed, falling back: {error}"),
                );
                None
            }
        }
    } else {
        None
    };

    let stored = match stored {
        Some(value) => value,
        None => {
            ensure_secret_service();
            let entry =
                Entry::new(LINUX_KEYRING_SERVICE, LINUX_KEYRING_LEGACY_USER).map_err(|error| {
                    crate::diagnostics::event(
                        "WARN",
                        format!("account session keyring entry creation failed: {error}"),
                    );
                    ProtectionError::Unavailable
                })?;
            entry.get_password().map_err(|error| {
                crate::diagnostics::event(
                    "WARN",
                    format!("account session keyring read failed: {error}"),
                );
                ProtectionError::Unavailable
            })?
        }
    };
    let mut pad = STANDARD.decode(stored.trim()).map_err(|error| {
        crate::diagnostics::event(
            "WARN",
            format!("account session keyring value could not be decoded: {error}"),
        );
        ProtectionError::Platform
    })?;
    let mut plaintext = protected.to_vec();
    if plaintext.len() != pad.len() {
        wipe(&mut pad);
        crate::diagnostics::event(
            "WARN",
            "account session keyring value does not match the saved envelope",
        );
        return Err(ProtectionError::Platform);
    }
    for (byte, pad_byte) in plaintext.iter_mut().zip(pad.iter()) {
        *byte ^= *pad_byte;
    }
    wipe(&mut pad);
    Ok(plaintext)
}

#[cfg(all(
    not(windows),
    not(target_os = "linux"),
    not(any(test, feature = "test-support"))
))]
fn protect_platform(_plaintext: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    Err(ProtectionError::Unavailable)
}

#[cfg(all(
    not(windows),
    not(target_os = "linux"),
    not(any(test, feature = "test-support"))
))]
fn unprotect_platform(_protected: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    Err(ProtectionError::Unavailable)
}

#[cfg(all(not(windows), any(test, feature = "test-support")))]
fn protect_platform(plaintext: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    Ok(plaintext
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ APP_ENTROPY[index % APP_ENTROPY.len()] ^ 0xA5)
        .collect())
}

#[cfg(all(not(windows), any(test, feature = "test-support")))]
fn unprotect_platform(protected: &[u8]) -> Result<Vec<u8>, ProtectionError> {
    Ok(protected
        .iter()
        .enumerate()
        .map(|(index, byte)| byte ^ APP_ENTROPY[index % APP_ENTROPY.len()] ^ 0xA5)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trips_without_plaintext_in_storage() {
        let plaintext = br#"{"murglar":"secret-token"}"#;
        let protected = protect(plaintext).unwrap();
        assert!(
            !protected
                .windows(b"secret-token".len())
                .any(|window| window == b"secret-token")
        );
        assert!(serde_json::from_slice::<serde_json::Value>(&protected).is_err());
        let mut decoded = unprotect(&protected).unwrap();
        assert_eq!(decoded, plaintext);
        wipe(&mut decoded);
    }

    #[test]
    fn envelope_rejects_bad_magic_version_length_and_bounds() {
        let plaintext = b"session";
        let protected = protect(plaintext).unwrap();

        for invalid in [
            {
                let mut bytes = protected.clone();
                bytes[0] ^= 1;
                bytes
            },
            {
                let mut bytes = protected.clone();
                bytes[MAGIC.len()] = 99;
                bytes
            },
            {
                let mut bytes = protected.clone();
                bytes.pop();
                bytes
            },
        ] {
            assert_eq!(unprotect(&invalid), Err(ProtectionError::InvalidEnvelope));
        }
        assert_eq!(
            protect(&vec![0; MAX_PLAINTEXT_LEN + 1]),
            Err(ProtectionError::TooLarge)
        );
        let payload_len = MAX_PROTECTED_LEN + 1;
        let mut oversized = Vec::with_capacity(HEADER_LEN + payload_len);
        oversized.extend_from_slice(MAGIC);
        oversized.extend_from_slice(&VERSION.to_le_bytes());
        oversized.extend_from_slice(&0_u16.to_le_bytes());
        oversized.extend_from_slice(&(payload_len as u32).to_le_bytes());
        oversized.resize(HEADER_LEN + payload_len, 0xA5);
        assert_eq!(unprotect(&oversized), Err(ProtectionError::InvalidEnvelope));
    }

    #[test]
    fn keyed_envelope_round_trips_and_rejects_tampering() {
        let key = random_bytes_32();
        let plaintext = br#"{"murglar":"secret-token","soundcloud":"sc-token"}"#;
        let first = seal_keyed(plaintext, &key).unwrap();
        let second = seal_keyed(plaintext, &key).unwrap();
        assert_ne!(first, second, "fresh random nonces should vary ciphertext");
        assert!(
            !first
                .windows(b"secret-token".len())
                .any(|window| window == b"secret-token")
        );

        let (version, payload) = parse_envelope(&first).unwrap();
        assert_eq!(version, VERSION_KEYED);
        let mut decoded = open_keyed(&first, payload, &key).unwrap();
        assert_eq!(decoded, plaintext);
        wipe(&mut decoded);

        let mut wrong_key = key;
        wrong_key[0] ^= 1;
        assert_eq!(
            open_keyed(&first, payload, &wrong_key),
            Err(ProtectionError::InvalidEnvelope)
        );

        for offset in [0, HEADER_LEN, HEADER_LEN + KEYED_NONCE_LEN, first.len() - 1] {
            let mut tampered = first.clone();
            tampered[offset] ^= 0x80;
            let result = parse_envelope(&tampered)
                .and_then(|(_, payload)| open_keyed(&tampered, payload, &key));
            assert_eq!(result, Err(ProtectionError::InvalidEnvelope));
        }
    }

    #[test]
    fn secret_service_activation_only_runs_for_kde_compat_fallback() {
        assert_eq!(secret_service_action(true, &[]), SecretServiceAction::Ready);
        assert_eq!(
            secret_service_action(
                false,
                &[
                    "org.freedesktop.secrets".to_owned(),
                    "org.kde.secretservicecompat".to_owned(),
                ],
            ),
            SecretServiceAction::Ready
        );
        assert_eq!(
            secret_service_action(false, &["org.kde.secretservicecompat".to_owned()]),
            SecretServiceAction::ActivateKdeCompat
        );
        assert_eq!(
            secret_service_action(false, &["org.kde.kwalletd6".to_owned()]),
            SecretServiceAction::Ready
        );
    }

    #[test]
    fn kwallet_setup_runs_only_when_script_exists_and_wallet_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("steamos-setup-kwallet");
        let data = dir.path().join("share");
        assert!(!kwallet_needs_setup(&script, &data));

        std::fs::write(&script, b"#!/bin/sh\n").unwrap();
        assert!(kwallet_needs_setup(&script, &data));

        std::fs::create_dir_all(data.join("kwalletd")).unwrap();
        std::fs::write(data.join("kwalletd").join("kdewallet.kwl"), b"wallet").unwrap();
        assert!(!kwallet_needs_setup(&script, &data));
    }

    #[test]
    fn parent_runtime_bus_detects_nested_sessions_only() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested_plasma");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            parent_runtime_bus_address(Some(&nested), Some("unix:path=/tmp/dbus-nested")),
            None
        );

        let bus_path = dir.path().join("bus");
        #[cfg(unix)]
        let _listener = std::os::unix::net::UnixListener::bind(&bus_path).unwrap();
        #[cfg(not(unix))]
        std::fs::write(&bus_path, b"").unwrap();

        let expected = format!("unix:path={}", bus_path.to_str().unwrap());
        assert_eq!(
            parent_runtime_bus_address(Some(&nested), Some("unix:path=/tmp/dbus-nested")),
            Some(expected.clone())
        );
        assert_eq!(
            parent_runtime_bus_address(Some(&nested), Some(&expected)),
            None
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_keyring_entry_is_distinguished_from_backend_errors() {
        assert!(is_missing_keyring_entry(&keyring::Error::NoEntry));
        assert!(!is_missing_keyring_entry(&keyring::Error::Invalid(
            "master key".into(),
            "not UTF-8".into(),
        )));
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_guard_wipes_full_oversized_allocation_before_free() {
        use std::{cell::Cell, rc::Rc};
        use windows::Win32::System::Memory::{LMEM_FIXED, LocalAlloc};

        let length = MAX_PROTECTED_LEN + 257;
        let allocation = unsafe { LocalAlloc(LMEM_FIXED, length) }.unwrap();
        // The guard immediately becomes the sole owner of this LocalAlloc block.
        let mut guard = unsafe { DpapiBufferGuard::new(allocation.0.cast(), length) };
        unsafe { std::slice::from_raw_parts_mut(guard.pointer, length) }.fill(0xA5);
        let observed = Rc::new(Cell::new(false));
        let result = Rc::clone(&observed);
        guard.before_free = Some(Box::new(move |bytes| {
            // Record the observation without panicking before LocalFree runs.
            result.set(bytes.len() == length && bytes.iter().all(|byte| *byte == 0));
        }));

        drop(guard);

        assert!(
            observed.get(),
            "the full returned allocation must be wiped before freeing"
        );
    }
}
