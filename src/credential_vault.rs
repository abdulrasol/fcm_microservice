//! The service account files in D1, encrypted (Worker build).
//!
//! A Worker has no disk. Each file is encrypted with AES-256-GCM before it is
//! stored; the key is the secret `CREDENTIALS_KEY`, so a copy of the database
//! alone reveals nothing. The app name is authenticated data: the row of one
//! app cannot be used for another.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::RngCore;

const NONCE_BYTES: usize = 12;

fn nonce(bytes: &[u8]) -> Option<Nonce<aes_gcm::aead::consts::U12>> {
    <[u8; NONCE_BYTES]>::try_from(bytes).ok().map(Into::into)
}

/// Encrypts and decrypts one stored file.
pub struct FileCipher(Aes256Gcm);

impl FileCipher {
    /// Reads the key: 32 bytes in base64.
    pub fn new(encoded_key: &str) -> Result<Self, String> {
        STANDARD
            .decode(encoded_key.trim())
            .ok()
            .and_then(|key| Aes256Gcm::new_from_slice(&key).ok())
            .map(Self)
            .ok_or_else(|| "CREDENTIALS_KEY must be 32 bytes in base64".to_string())
    }

    /// The nonce followed by the ciphertext, in base64.
    pub fn seal(&self, app: &str, file: &[u8]) -> Option<String> {
        let mut sealed = [0_u8; NONCE_BYTES].to_vec();
        rand::rngs::OsRng.fill_bytes(&mut sealed);
        let payload = Payload {
            msg: file,
            aad: app.as_bytes(),
        };
        let ciphertext = self
            .0
            .encrypt(&nonce(&sealed)?, payload)
            .ok()?;
        sealed.extend(ciphertext);
        Some(STANDARD.encode(sealed))
    }

    /// `None` when the row was changed, moved, or sealed with another key.
    pub fn open(&self, app: &str, sealed: &str) -> Option<Vec<u8>> {
        let sealed = STANDARD.decode(sealed).ok()?;
        let (nonce, ciphertext) = sealed.split_at_checked(NONCE_BYTES)?;
        let payload = Payload {
            msg: ciphertext,
            aad: app.as_bytes(),
        };
        self.0.decrypt(&self::nonce(nonce)?, payload).ok()
    }
}

/// The encrypted files of every app.
#[cfg(target_arch = "wasm32")]
pub struct CredentialVault {
    pool: sqlx::SqlitePool,
    cipher: FileCipher,
}

#[cfg(target_arch = "wasm32")]
impl CredentialVault {
    pub fn new(pool: sqlx::SqlitePool, cipher: FileCipher) -> Self {
        Self { pool, cipher }
    }

    pub async fn apps(&self) -> Vec<String> {
        match sqlx::query_scalar("SELECT app FROM credential_files ORDER BY app")
            .fetch_all(&self.pool)
            .await
        {
            Ok(apps) => apps,
            Err(error) => {
                tracing::error!("the credential files could not be listed: {}", error);
                Vec::new()
            }
        }
    }

    pub async fn read(&self, app: &str) -> Option<Vec<u8>> {
        let sealed: Option<String> =
            match sqlx::query_scalar("SELECT sealed FROM credential_files WHERE app = ?")
                .bind(app)
                .fetch_optional(&self.pool)
                .await
            {
                Ok(sealed) => sealed,
                Err(error) => {
                    tracing::error!("the credential file of {} could not be read: {}", app, error);
                    None
                }
            };
        let file = self.cipher.open(app, sealed.as_deref()?);
        if file.is_none() {
            tracing::error!("the credential file of {} could not be decrypted", app);
        }
        file
    }

    pub async fn write(
        &self,
        app: &str,
        file: &[u8],
    ) -> Result<(), crate::credentials::CredentialError> {
        use crate::credentials::CredentialError;

        let sealed = self.cipher.seal(app, file).ok_or(CredentialError::Io)?;
        sqlx::query(
            "INSERT INTO credential_files (app, sealed) VALUES (?, ?) \
             ON CONFLICT(app) DO UPDATE SET sealed = excluded.sealed, \
             updated_at = CURRENT_TIMESTAMP",
        )
        .bind(app)
        .bind(sealed)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(|error| {
            tracing::error!("the credential file of {} could not be stored: {}", app, error);
            CredentialError::Io
        })
    }

    pub async fn delete(&self, app: &str) -> Result<(), crate::credentials::CredentialError> {
        sqlx::query("DELETE FROM credential_files WHERE app = ?")
            .bind(app)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|error| {
                tracing::error!("the credential file of {} could not be removed: {}", app, error);
                crate::credentials::CredentialError::Io
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher(byte: u8) -> FileCipher {
        FileCipher::new(&STANDARD.encode([byte; 32])).expect("the key is valid")
    }

    #[test]
    fn a_sealed_file_opens_only_for_its_app_and_key() {
        let sealed = cipher(1).seal("watt", b"secret file").expect("sealed");
        assert!(!sealed.contains("secret"));
        assert_eq!(cipher(1).open("watt", &sealed).as_deref(), Some(&b"secret file"[..]));
        assert_eq!(cipher(1).open("meaad", &sealed), None);
        assert_eq!(cipher(2).open("watt", &sealed), None);
        assert_eq!(cipher(1).open("watt", "AAAA"), None);
    }

    #[test]
    fn every_seal_uses_a_new_nonce() {
        let cipher = cipher(1);
        assert_ne!(cipher.seal("watt", b"file"), cipher.seal("watt", b"file"));
    }

    #[test]
    fn a_short_key_is_refused() {
        assert!(FileCipher::new(&STANDARD.encode([1; 16])).is_err());
        assert!(FileCipher::new("not base64!").is_err());
    }
}
